//! The shape every scanner's collectors share. A collector is one
//! service's list calls for one scope: an AWS account and region, a
//! batch of Azure subscriptions, a Google Cloud project, folder or
//! organization, or an OCI compartment and region. The runner runs each collector, records
//! failures by API name, logs what came back, and merges it.

pub mod http;

use precip_types::scan::{
    Edge, Relationship, Resource, ResourceKind, ScanTarget, TargetStatus,
};
use precip_types::{AccountId, Arn, Body, Region, Scan, ScanEvent};
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;
use tracing::Instrument;

/// Where a scan reports its progress. The default reports to nobody, for
/// a headless scan.
#[derive(Debug, Clone, Default)]
pub struct Progress(Option<UnboundedSender<ScanEvent>>);

/// Which accounts a scan reads: an include list, empty for every account,
/// and an exclude list, which wins.
#[derive(Debug, Clone, Copy)]
pub struct Selection<'a, S> {
    pub only: &'a [S],
    pub except: &'a [S],
}

impl<S: AsRef<str>> Selection<'_, S> {
    /// Whether an account passes both lists, matched on any of its keys
    /// (an id, a number, a name) without regard to case.
    pub fn includes(&self, keys: &[&str]) -> bool {
        let named = |list: &[S]| {
            list.iter().any(|x| {
                keys.iter().any(|k| k.eq_ignore_ascii_case(x.as_ref()))
            })
        };
        (self.only.is_empty() || named(self.only)) && !named(self.except)
    }
}

/// What scanning some accounts gave: each target attempted, and
/// everything read from them.
#[derive(Debug, Default)]
pub struct Scanned {
    pub targets: Vec<ScanTarget>,
    pub collected: Collected,
}

impl Scanned {
    /// Wait for every task and record what they found in `scan`, in key
    /// order whichever finished first. A task that panicked is an error,
    /// because its targets and resources would otherwise be missing from
    /// the scan with nothing to show for it.
    pub async fn join_into<K: Ord + 'static>(
        mut tasks: tokio::task::JoinSet<(K, Self)>,
        scan: &mut Scan,
    ) -> Result<(), tokio::task::JoinError> {
        let mut done = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            done.push(joined?);
        }
        done.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (_, scanned) in done {
            scanned.add_to(scan);
        }
        Ok(())
    }

    /// Record this in the scan it is part of.
    pub fn add_to(self, scan: &mut Scan) {
        scan.targets.extend(self.targets);
        scan.resources.extend(self.collected.resources);
        scan.relationships.extend(self.collected.relationships);
    }
}

impl Progress {
    /// Report to the receiver of `events`.
    pub fn to(events: UnboundedSender<ScanEvent>) -> Self {
        Self(Some(events))
    }

    /// Send a progress event if anyone is listening.
    pub fn send(&self, event: ScanEvent) {
        if let Some(events) = &self.0 {
            // A closed receiver means nobody is watching; the scan goes on.
            let _ = events.send(event);
        }
    }

    /// Report an account that could not be scanned at all. It is one
    /// failed target for every region, so the scan counts it.
    pub fn skip_account(
        &self,
        account_id: AccountId,
        reason: String,
    ) -> Scanned {
        self.send(ScanEvent::AccountSkipped {
            account_id: account_id.clone(),
            reason: reason.clone(),
        });
        Scanned {
            targets: vec![ScanTarget {
                account_id,
                region: Region::every(),
                status: TargetStatus::Failed(reason),
            }],
            collected: Collected::default(),
        }
    }

    /// Report accounts scanned together in one pass over every region, as
    /// Azure and Google Cloud scan them: each gets one target with the
    /// batch's status and the progress events an account and region scan
    /// would send.
    pub fn finish_batch(
        &self,
        accounts: &[AccountId],
        collected: Collected,
        status: &TargetStatus,
    ) -> Scanned {
        let mut per_account: HashMap<&str, usize> = HashMap::new();
        for r in &collected.resources {
            *per_account.entry(r.account_id.as_str()).or_default() += 1;
        }
        let mut targets = Vec::new();
        for id in accounts {
            let resources = per_account.get(id.as_str()).copied().unwrap_or(0);
            self.send(ScanEvent::RegionsPlanned {
                account_id: id.clone(),
                regions: 1,
                skipped: 0,
            });
            self.send(ScanEvent::RegionFinished {
                account_id: id.clone(),
                region: Region::every(),
                status: status.clone(),
                resources,
            });
            self.send(ScanEvent::AccountFinished {
                account_id: id.clone(),
                resources,
            });
            targets.push(ScanTarget {
                account_id: id.clone(),
                region: Region::every(),
                status: status.clone(),
            });
        }
        Scanned { targets, collected }
    }

    /// Scan one account's regions, as AWS and OCI scan them: each of
    /// `skipped` is recorded empty, the rest run `scan` up to `at_once` at a
    /// time and are reported as they finish, and a region whose task panics
    /// is recorded failed rather than left out. Targets come back sorted by
    /// region.
    pub async fn scan_regions<F, Fut>(
        &self,
        account: &AccountId,
        regions: Vec<Region>,
        skipped: Vec<Region>,
        at_once: usize,
        scan: F,
    ) -> Scanned
    where
        F: Fn(Region) -> Fut,
        Fut: Future<Output = (Collected, TargetStatus)> + Send + 'static,
    {
        self.send(ScanEvent::RegionsPlanned {
            account_id: account.clone(),
            regions: regions.len(),
            skipped: skipped.len(),
        });
        let limit = Arc::new(tokio::sync::Semaphore::new(at_once));
        let mut tasks = tokio::task::JoinSet::new();
        let mut task_regions = HashMap::new();
        for region in regions {
            let limit = limit.clone();
            let work = scan(region.clone());
            let handle = tasks.spawn(async move {
                let _permit = limit.acquire_owned().await;
                work.await
            });
            task_regions.insert(handle.id(), region);
        }
        let mut done: Vec<(Region, Collected, TargetStatus)> = Vec::new();
        while let Some(joined) = tasks.join_next_with_id().await {
            let (region, got, status) = match joined {
                Ok((id, (got, status))) => {
                    (task_regions.remove(&id).unwrap_or_default(), got, status)
                }
                Err(e) => {
                    let region =
                        task_regions.remove(&e.id()).unwrap_or_default();
                    tracing::error!(%region, error = %e, "region task panicked");
                    let status = TargetStatus::Failed(format!(
                        "region scan panicked: {e}"
                    ));
                    (region, Collected::default(), status)
                }
            };
            self.send(ScanEvent::RegionFinished {
                account_id: account.clone(),
                region: region.clone(),
                status: status.clone(),
                resources: got.resources.len(),
            });
            done.push((region, got, status));
        }
        // A fixed order whichever region finished first.
        done.sort_by(|a, b| a.0.cmp(&b.0));
        let mut targets: Vec<ScanTarget> = skipped
            .into_iter()
            .map(|region| ScanTarget {
                account_id: account.clone(),
                region,
                status: TargetStatus::Empty,
            })
            .collect();
        let mut out = Collected::default();
        for (region, got, status) in done {
            out.resources.extend(got.resources);
            out.relationships.extend(got.relationships);
            targets.push(ScanTarget {
                account_id: account.clone(),
                region,
                status,
            });
        }
        targets.sort_by(|a, b| a.region.cmp(&b.region));
        self.send(ScanEvent::AccountFinished {
            account_id: account.clone(),
            resources: out.resources.len(),
        });
        Scanned { targets, collected: out }
    }
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Default)]
pub struct Collected {
    pub resources: Vec<Resource>,
    pub relationships: Vec<Relationship>,
    /// Tags to merge into resources collected earlier, by ARN. Existing
    /// keys are kept; missing ones are added.
    pub tag_updates: Vec<(Arn, BTreeMap<String, String>)>,
}

impl Collected {
    /// Fold another collector's output into this one.
    fn absorb(&mut self, other: Collected) {
        if !other.tag_updates.is_empty() {
            let by_arn: HashMap<Arn, usize> = self
                .resources
                .iter()
                .enumerate()
                .map(|(i, r)| (r.arn.clone(), i))
                .collect();
            for (arn, tags) in other.tag_updates {
                if let Some(&i) = by_arn.get(&arn) {
                    for (k, v) in tags {
                        self.resources[i].tags.entry(k).or_insert(v);
                    }
                }
            }
        }
        self.resources.extend(other.resources);
        self.relationships.extend(other.relationships);
    }

    /// Log what one collector brought back.
    fn log(&self, api: &'static str) {
        tracing::info!(
            api,
            resources = self.resources.len(),
            relationships = self.relationships.len(),
            tag_updates = self.tag_updates.len(),
            "collected"
        );
    }

    /// Resources of one kind collected so far.
    pub fn of_kind(
        &self,
        kind: ResourceKind,
    ) -> impl Iterator<Item = &Resource> {
        self.resources.iter().filter(move |r| r.kind() == kind)
    }

    /// The distinct values `field` picks out of the bodies collected so
    /// far, sorted.
    pub fn distinct<'a, I>(
        &'a self,
        field: impl Fn(&'a Body) -> I,
    ) -> Vec<String>
    where
        I: IntoIterator<Item = &'a str>,
    {
        let mut v: Vec<String> = self
            .resources
            .iter()
            .flat_map(|r| field(&r.body))
            .map(str::to_string)
            .collect();
        v.sort();
        v.dedup();
        v
    }

    /// Add an edge between two resources.
    pub fn relate(&mut self, from: Arn, edge: Edge, to: Arn) {
        self.relationships.push(Relationship {
            from_arn: from,
            edge,
            to_arn: to,
        });
    }
}

/// An API string as an owned body field.
pub fn own(s: Option<&str>) -> Option<String> {
    s.map(str::to_string)
}

/// API strings as an owned body list.
pub fn owned<'a>(items: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    items.into_iter().map(str::to_string).collect()
}

/// One failed API call, named so the report can say which permission or
/// service was the problem.
#[derive(Debug, thiserror::Error)]
#[error("{api}")]
pub struct CollectError {
    pub api: &'static str,
    #[source]
    pub source: Box<dyn std::error::Error + Send + Sync>,
}

impl CollectError {
    pub fn new<E>(api: &'static str) -> impl FnOnce(E) -> Self
    where
        E: std::error::Error + Send + Sync + 'static,
    {
        move |e| Self { api, source: Box::new(e) }
    }

    /// Note the failure of the collector `name` for the scope's report.
    fn record(&self, name: &'static str, failures: &mut Vec<String>) {
        tracing::warn!(api = name, error = %self.source, "collector failed");
        failures.push(format!("{}: {}", self.api, error_chain(&*self.source)));
    }
}

/// The error and every source below it, joined, so a stored failure says
/// why (throttled, access denied, timeout) and not only which API.
pub fn error_chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut parts = vec![e.to_string()];
    let mut cur = e.source();
    while let Some(s) = cur {
        parts.push(s.to_string());
        cur = s.source();
    }
    parts.dedup();
    parts.join(": ")
}

/// When a collector runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    /// Concurrently with the other first-stage collectors.
    First,
    /// After the first stage, one at a time in registry order, reading
    /// everything collected before it.
    Second,
}

/// A collector as it is written: one service's calls for one scope.
pub trait Collect: Send + Sync + 'static {
    /// What the collector reads from: credentials and scope.
    type Context: Send + Sync + 'static;
    /// The API the collector calls, used in logs and partial-scan reports.
    const API: &'static str;
    const STAGE: Stage = Stage::First;

    /// `prior` holds everything collectors earlier in the registry
    /// produced for this scope, so a second-stage collector can describe
    /// only what is referenced (images in use, machine sizes in use).
    fn collect(
        &self,
        ctx: &Self::Context,
        prior: &Collected,
    ) -> impl Future<Output = Result<Collected, CollectError>> + Send;
}

/// A collector as the runner holds it.
trait Collector<C>: Send + Sync {
    fn name(&self) -> &'static str;
    fn stage(&self) -> Stage;
    fn collect<'a>(
        &'a self,
        ctx: &'a C,
        prior: &'a Collected,
    ) -> BoxFuture<'a, Result<Collected, CollectError>>;
}

impl<T: Collect> Collector<T::Context> for T {
    fn name(&self) -> &'static str {
        T::API
    }

    fn stage(&self) -> Stage {
        T::STAGE
    }

    fn collect<'a>(
        &'a self,
        ctx: &'a T::Context,
        prior: &'a Collected,
    ) -> BoxFuture<'a, Result<Collected, CollectError>> {
        Box::pin(Collect::collect(self, ctx, prior))
    }
}

/// The collectors that read one kind of scope, in registry order.
pub struct Collectors<C>(Vec<Arc<dyn Collector<C>>>);

impl<C> Default for Collectors<C> {
    fn default() -> Self {
        Self(Vec::new())
    }
}

impl<C: Send + Sync + 'static> Collectors<C> {
    /// These collectors and then `collector`.
    pub fn with(mut self, collector: impl Collect<Context = C>) -> Self {
        self.0.push(Arc::new(collector));
        self
    }

    /// The stage of each collector, in registry order.
    pub fn stages(&self) -> impl Iterator<Item = Stage> {
        self.0.iter().map(|c| c.stage())
    }

    /// Run every collector for one scope. Collectors that do not depend on
    /// earlier results run concurrently; the second stage runs once those
    /// finish, one at a time in registry order. A failed collector marks the
    /// scope partial; all failing marks it failed. Nothing is dropped silently.
    pub async fn run(self, ctx: C) -> (Collected, TargetStatus) {
        let ctx = Arc::new(ctx);
        let total = self.0.len();
        let (second, first): (Vec<_>, Vec<_>) =
            self.0.into_iter().partition(|c| c.stage() == Stage::Second);

        let mut failures: Vec<String> = Vec::new();
        let mut so_far = Self::run_stage(first, &ctx, &mut failures).await;

        // Second-stage collectors may depend on each other (instance types
        // come from launch templates), so they run one at a time in order,
        // each reading everything collected before it.
        for c in second {
            match c.collect(&ctx, &so_far).await {
                Ok(got) => {
                    got.log(c.name());
                    so_far.absorb(got);
                }
                Err(e) => e.record(c.name(), &mut failures),
            }
        }

        let status = if failures.is_empty() {
            TargetStatus::Scanned
        } else if failures.len() == total {
            TargetStatus::Failed(failures.join(", "))
        } else {
            TargetStatus::Partial(failures.join(", "))
        };
        (so_far, status)
    }

    /// Run a set of collectors concurrently and merge their output in a fixed
    /// order so results are deterministic.
    async fn run_stage(
        collectors: Vec<Arc<dyn Collector<C>>>,
        ctx: &Arc<C>,
        failures: &mut Vec<String>,
    ) -> Collected {
        let prior = Arc::new(Collected::default());
        let mut tasks = tokio::task::JoinSet::new();
        let mut names = HashMap::new();
        for (i, c) in collectors.into_iter().enumerate() {
            let ctx = ctx.clone();
            let prior = prior.clone();
            let span = tracing::Span::current();
            let name = c.name();
            let handle = tasks.spawn(
                async move {
                    let result = c.collect(&ctx, &prior).await;
                    (i, c.name(), result)
                }
                .instrument(span),
            );
            names.insert(handle.id(), name);
        }
        let mut results = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(r) => results.push(r),
                Err(e) => {
                    let name =
                        names.get(&e.id()).copied().unwrap_or("collector");
                    tracing::error!(api = name, error = %e, "collector task panicked");
                    failures.push(format!("{name}: collector panicked: {e}"));
                }
            }
        }
        results.sort_by_key(|(i, _, _)| *i);

        let mut out = Collected::default();
        for (_, name, result) in results {
            match result {
                Ok(got) => {
                    got.log(name);
                    out.absorb(got);
                }
                Err(e) => e.record(name, failures),
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use precip_types::body::Instance;
    use precip_types::{Provider, Region};

    struct Ctx;

    struct Panics;

    impl Collect for Panics {
        type Context = Ctx;
        const API: &'static str = "test:Panics";

        async fn collect(
            &self,
            _ctx: &Ctx,
            _prior: &Collected,
        ) -> Result<Collected, CollectError> {
            panic!("collector bug")
        }
    }

    fn instance(arn: &str) -> Resource {
        Resource {
            arn: Arn::from(arn),
            account_id: "1".into(),
            region: Region::from("r"),
            tags: BTreeMap::new(),
            body: Body::Instance(Instance::default()),
        }
    }

    struct Works;

    impl Collect for Works {
        type Context = Ctx;
        const API: &'static str = "test:Works";

        async fn collect(
            &self,
            _ctx: &Ctx,
            _prior: &Collected,
        ) -> Result<Collected, CollectError> {
            let mut out = Collected::default();
            out.resources.push(instance("i-1"));
            Ok(out)
        }
    }

    #[derive(Debug, thiserror::Error)]
    #[error("denied")]
    struct Denied;

    struct Fails;

    impl Collect for Fails {
        type Context = Ctx;
        const API: &'static str = "test:Fails";

        async fn collect(
            &self,
            _ctx: &Ctx,
            _prior: &Collected,
        ) -> Result<Collected, CollectError> {
            Err(CollectError::new(Self::API)(Denied))
        }
    }

    /// Second stage: counts what the first stage collected and tags it.
    struct Counts;

    impl Collect for Counts {
        type Context = Ctx;
        const API: &'static str = "test:Counts";
        const STAGE: Stage = Stage::Second;

        async fn collect(
            &self,
            _ctx: &Ctx,
            prior: &Collected,
        ) -> Result<Collected, CollectError> {
            let mut out = Collected::default();
            out.tag_updates.push((
                Arn::from("i-1"),
                BTreeMap::from([(
                    "seen".to_string(),
                    prior.resources.len().to_string(),
                )]),
            ));
            Ok(out)
        }
    }

    fn block_on<F: Future>(f: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(f)
    }

    #[test]
    fn a_panicking_collector_is_recorded_as_a_failure() {
        let (got, status) =
            block_on(Collectors::default().with(Panics).with(Works).run(Ctx));
        assert_eq!(got.resources.len(), 1);
        let TargetStatus::Partial(e) = status else { panic!("{status:?}") };
        assert!(e.starts_with("test:Panics: collector panicked"));
    }

    #[test]
    fn second_stage_reads_the_first_and_failures_name_their_api() {
        let (got, status) = block_on(
            Collectors::default().with(Counts).with(Works).with(Fails).run(Ctx),
        );
        assert_eq!(
            got.resources[0].tags.get("seen").map(String::as_str),
            Some("1")
        );
        assert_eq!(status, TargetStatus::Partial("test:Fails: denied".into()));
    }

    #[test]
    fn every_collector_failing_fails_the_scope() {
        let (_, status) = block_on(Collectors::default().with(Fails).run(Ctx));
        assert_eq!(status, TargetStatus::Failed("test:Fails: denied".into()));
        let (_, status) = block_on(Collectors::default().run(Ctx));
        assert_eq!(
            status,
            TargetStatus::Scanned,
            "nothing to run is not a failure"
        );
    }

    #[test]
    fn tag_updates_keep_existing_keys() {
        let mut a = Collected::default();
        let mut r = instance("i-1");
        r.tags.insert("Name".into(), "web".into());
        a.resources.push(r);
        let mut b = Collected::default();
        b.tag_updates.push((
            Arn::from("i-1"),
            BTreeMap::from([
                ("Name".to_string(), "other".to_string()),
                ("App".to_string(), "shop".to_string()),
            ]),
        ));
        b.tag_updates.push((Arn::from("missing"), BTreeMap::new()));
        a.absorb(b);
        assert_eq!(a.resources[0].tags["Name"], "web");
        assert_eq!(a.resources[0].tags["App"], "shop");
    }

    #[test]
    fn selection_matches_any_key_ignoring_case() {
        let none: [&str; 0] = [];
        let includes = |only: &[&str], except: &[&str], keys: &[&str]| {
            Selection { only, except }.includes(keys)
        };
        assert!(includes(&none, &none, &["a", "1"]));
        assert!(includes(&["123"], &none, &["shop", "123"]));
        assert!(includes(&["SHOP"], &none, &["Shop"]));
        assert!(!includes(&["other"], &none, &["shop"]));
        assert!(!includes(&none, &["123"], &["shop", "123"]));
        assert!(!includes(&["shop"], &["shop"], &["shop"]), "exclusion wins");
    }

    #[test]
    fn a_skipped_account_is_reported_and_is_one_failed_target() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let skipped =
            Progress::to(tx).skip_account("1".into(), "closed".into());
        assert!(matches!(
            rx.try_recv(),
            Ok(ScanEvent::AccountSkipped { reason, .. }) if reason == "closed"
        ));
        let [target] = skipped.targets.as_slice() else { panic!("one target") };
        assert_eq!(target.region, Region::every());
        assert_eq!(target.status, TargetStatus::Failed("closed".into()));
    }

    #[test]
    fn a_batch_reports_each_account_with_its_own_count() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut got = Collected::default();
        got.resources.push(instance("i-1"));
        let accounts = [AccountId::from("1"), AccountId::from("2")];
        let Scanned { targets, .. } = Progress::to(tx).finish_batch(
            &accounts,
            got,
            &TargetStatus::Scanned,
        );
        assert_eq!(targets.len(), 2);
        assert!(targets.iter().all(|t| t.region == Region::every()));
        let mut finished = Vec::new();
        while let Ok(e) = rx.try_recv() {
            if let ScanEvent::AccountFinished { account_id, resources } = e {
                finished.push((account_id.to_string(), resources));
            }
        }
        assert_eq!(finished, [("1".to_string(), 1), ("2".to_string(), 0)]);
    }

    #[tokio::test]
    async fn regions_run_skipped_ones_are_empty_and_a_panic_fails_its_region() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let account = AccountId::from("1");
        let regions =
            ["us-west-2", "eu-west-1", "boom"].map(Region::from).to_vec();
        let Scanned { targets, collected } = Progress::to(tx)
            .scan_regions(
                &account,
                regions,
                vec![Region::from("ap-south-1")],
                2,
                |region| async move {
                    assert_ne!(
                        region.as_str(),
                        "boom",
                        "region task panicked on purpose"
                    );
                    let mut c = Collected::default();
                    c.resources.push(instance(&format!("i-{region}")));
                    (c, TargetStatus::Scanned)
                },
            )
            .await;
        let summary: Vec<(&str, &str)> = targets
            .iter()
            .map(|t| (t.region.as_str(), t.status.as_str()))
            .collect();
        assert_eq!(
            summary,
            [
                ("ap-south-1", "empty"),
                ("boom", "failed"),
                ("eu-west-1", "scanned"),
                ("us-west-2", "scanned"),
            ]
        );
        assert_eq!(collected.resources.len(), 2);
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        assert!(matches!(
            events.first(),
            Some(ScanEvent::RegionsPlanned { regions: 3, skipped: 1, .. })
        ));
        assert!(matches!(
            events.last(),
            Some(ScanEvent::AccountFinished { resources: 2, .. })
        ));
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, ScanEvent::RegionFinished { .. }))
                .count(),
            3
        );
    }

    fn scanned(id: &str) -> Scanned {
        Scanned {
            targets: vec![ScanTarget {
                account_id: id.into(),
                region: Region::every(),
                status: TargetStatus::Scanned,
            }],
            collected: Collected {
                resources: vec![instance(id)],
                ..Default::default()
            },
        }
    }

    #[test]
    fn joined_tasks_are_recorded_in_key_order_whichever_finished_first() {
        let mut scan = Scan::start(Provider::Gcp, "me".to_string());
        block_on(async {
            let (first, wait) = tokio::sync::oneshot::channel::<()>();
            let mut tasks = tokio::task::JoinSet::new();
            tasks.spawn(async move {
                wait.await.unwrap();
                ("a", scanned("a"))
            });
            tasks.spawn(async move {
                first.send(()).unwrap();
                ("b", scanned("b"))
            });
            Scanned::join_into(tasks, &mut scan).await.unwrap();
        });
        let targets: Vec<&str> =
            scan.targets.iter().map(|t| t.account_id.as_str()).collect();
        assert_eq!(targets, ["a", "b"]);
        let arns: Vec<&str> =
            scan.resources.iter().map(|r| r.arn.as_str()).collect();
        assert_eq!(arns, ["a", "b"]);
    }

    #[test]
    fn a_panicked_task_is_an_error_and_records_nothing() {
        let mut scan = Scan::start(Provider::Oci, "me".to_string());
        let err = block_on(async {
            let mut tasks = tokio::task::JoinSet::new();
            tasks.spawn(async { ("a", scanned("a")) });
            tasks.spawn(async { panic!("task bug") });
            Scanned::join_into(tasks, &mut scan).await.unwrap_err()
        });
        assert!(err.is_panic());
        assert!(scan.targets.is_empty() && scan.resources.is_empty());
    }
}
