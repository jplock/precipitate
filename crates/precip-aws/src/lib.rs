//! Read-only discovery of an AWS estate. Every call here is a describe or
//! list; the shipped IAM policy grants nothing else.

mod accounts;
mod arn;
mod autoscaling;
mod cloudformation;
mod collect;
mod ec2;
mod elb;
mod explorer;
mod managed;
mod tagging;
mod vpc;

use aws_config::{BehaviorVersion, SdkConfig};
use precip_collect::{Collected, Progress, Scanned, Selection};
use precip_types::scan::TargetStatus;
use precip_types::{AccountId, Region};
use precip_types::{Provider, Scan, ScanEvent};

#[derive(Debug, thiserror::Error)]
pub enum ScanError {
    /// The partition (commercial, GovCloud, China) follows from the
    /// region, so precip does not guess one.
    #[error(
        "no AWS region configured; set one in the profile or AWS_REGION, such as us-east-1 or us-gov-west-1"
    )]
    NoRegion,
    #[error("calling sts:GetCallerIdentity")]
    CallerIdentity(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("listing regions")]
    Regions(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("listing organization accounts")]
    Organization(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("sts:GetCallerIdentity returned no {0}")]
    IdentityField(&'static str),
    #[error("caller ARN has no partition: {0}")]
    Partition(String),
    #[error("scan task failed: {0}")]
    Join(String),
}

/// Accounts scanned at once. API rate limits are per account, so this
/// bounds only local resources and the STS calls that assume roles.
const ACCOUNT_CONCURRENCY: usize = 8;
/// Regions scanned at once within one account. EC2 request rate limits are
/// per account per region, so regions do not contend with each other.
const REGION_CONCURRENCY: usize = 8;

/// Roles AWS itself creates in member accounts: the first by
/// Organizations when it creates an account, the second by Control Tower.
const DEFAULT_MEMBER_ROLES: &[&str] =
    &["OrganizationAccountAccessRole", "AWSControlTowerExecution"];

/// Scan options from the command line.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct Options {
    /// Roles to try in each member account, in order. The first one that
    /// can be assumed is used.
    pub member_roles: Vec<String>,
    /// Scan only these account ids. Empty means every active account.
    pub accounts: Vec<AccountId>,
    /// Never scan these account ids.
    pub exclude_accounts: Vec<AccountId>,
    /// Treat the caller's account as a lone account even if it is an
    /// Organization management account.
    pub single_account: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            member_roles: DEFAULT_MEMBER_ROLES
                .iter()
                .map(|r| r.to_string())
                .collect(),
            accounts: Vec::new(),
            exclude_accounts: Vec::new(),
            single_account: false,
        }
    }
}

/// The credentials a scan signs in with.
#[derive(Debug, Clone)]
pub struct Credential(SdkConfig);

impl Credential {
    /// Loads the default AWS credential chain, the same one the AWS CLI uses.
    pub async fn load(profile: Option<&str>) -> Self {
        // Many regions and accounts are described at once, so throttling is
        // expected. Adaptive mode rate-limits client side and retries with
        // backoff; the default standard mode gives up after three attempts.
        let retry =
            aws_config::retry::RetryConfig::adaptive().with_max_attempts(8);
        let mut loader =
            aws_config::defaults(BehaviorVersion::latest()).retry_config(retry);
        if let Some(p) = profile {
            loader = loader.profile_name(p);
        }
        Self(loader.load().await)
    }

    /// Scan the whole estate the credentials can reach. In a management
    /// account this is the management account plus every selected active
    /// member, each through the member role. Otherwise it is the one account.
    pub async fn scan(
        &self,
        opts: &Options,
        progress: &Progress,
    ) -> Result<Scan, ScanError> {
        let config = &self.0;
        if config.region().is_none() {
            return Err(ScanError::NoRegion);
        }
        let identity = accounts::caller_identity(config).await?;
        let mut scan = Scan::start(Provider::Aws, identity.arn.to_string());

        let in_org = !opts.single_account
            && accounts::is_management_account(config, &identity.account_id)
                .await;

        let members = if in_org {
            let all = accounts::list_accounts(config).await?;
            for a in &all {
                scan.resources.push(a.to_resource(&identity.partition));
            }
            all
        } else {
            Vec::new()
        };

        let accounts =
            Selection { only: &opts.accounts, except: &opts.exclude_accounts };
        let selected: Vec<accounts::MemberAccount> = members
            .into_iter()
            .filter(|a| a.id != identity.account_id)
            .filter(|a| accounts.includes(&[a.id.as_str(), a.name.as_str()]))
            .collect();

        tracing::info!(
            account = %identity.account_id,
            organization = in_org,
            members = selected.len(),
            "starting scan"
        );
        progress
            .send(ScanEvent::AccountsDiscovered { total: selected.len() + 1 });

        // One aggregator for the whole organization, if the management
        // account's Resource Explorer can see member accounts.
        let org_explorer = match explorer::Explorer::discover(config).await {
            Some(e)
                if in_org
                    && e.sees_other_accounts(&identity.account_id).await =>
            {
                Some(e)
            }
            _ => None,
        };

        let limit = std::sync::Arc::new(tokio::sync::Semaphore::new(
            ACCOUNT_CONCURRENCY,
        ));
        let mut tasks = tokio::task::JoinSet::new();

        // The caller's own account, with the caller's own credentials.
        {
            let config = config.clone();
            let identity = identity.clone();
            let own_name = scan
                .resources
                .iter()
                .find(|r| r.account_id == identity.account_id)
                .and_then(|r| r.name().map(str::to_string));
            let limit = limit.clone();
            let progress = progress.clone();
            tasks.spawn(async move {
                let _permit = limit.acquire_owned().await;
                let id = identity.account_id.clone();
                let scanned =
                    scan_account(&config, identity, own_name, None, &progress)
                        .await;
                (id, scanned)
            });
        }

        for member in selected {
            let base = config.clone();
            let partition = identity.partition.clone();
            let roles = opts.member_roles.clone();
            let limit = limit.clone();
            let progress = progress.clone();
            let org_explorer = org_explorer.clone();
            tasks.spawn(async move {
                let _permit = limit.acquire_owned().await;
                let id = member.id.clone();
                let scanned = scan_member(
                    &base,
                    &partition,
                    member,
                    &roles,
                    org_explorer.as_ref(),
                    &progress,
                )
                .await;
                (id, scanned)
            });
        }

        let mut outcomes = Vec::new();
        while let Some(joined) = tasks.join_next().await {
            match joined {
                Ok(outcome) => outcomes.push(outcome),
                Err(e) => return Err(ScanError::Join(e.to_string())),
            }
        }
        outcomes.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (_, scanned) in outcomes {
            scanned.add_to(&mut scan);
        }

        Ok(scan.finish())
    }
}

/// One member account, through the first of `roles` that can be assumed.
async fn scan_member(
    base: &SdkConfig,
    partition: &str,
    member: accounts::MemberAccount,
    roles: &[String],
    org_explorer: Option<&explorer::Explorer>,
    progress: &Progress,
) -> Scanned {
    if member.status != "ACTIVE" {
        let reason = format!("account status {}", member.status);
        return progress.skip_account(member.id, reason);
    }
    // The first call with an assumed role is the one that fails if
    // the role is missing or untrusted, so try each candidate until
    // GetCallerIdentity succeeds.
    let mut errors = Vec::new();
    for role in roles {
        let config =
            accounts::assume_member_role(base, partition, &member.id, role)
                .await;
        match accounts::caller_identity(&config).await {
            Ok(identity) => {
                tracing::info!(account = %member.id, role,
                            "assumed member role");
                return scan_account(
                    &config,
                    identity,
                    Some(member.name.clone()),
                    org_explorer,
                    progress,
                )
                .await;
            }
            Err(e) => errors.push(format!("{role}: {e}")),
        }
    }
    tracing::warn!(account = %member.id,
                errors = errors.join("; "), "could not assume any member role");
    let reason = format!("assume role: {}", errors.join("; "));
    progress.skip_account(member.id, reason)
}

/// Every enabled region of one account, scanned concurrently.
#[tracing::instrument(skip_all, fields(account = %identity.account_id))]
async fn scan_account(
    config: &SdkConfig,
    identity: accounts::CallerIdentity,
    name: Option<String>,
    org_explorer: Option<&explorer::Explorer>,
    progress: &Progress,
) -> Scanned {
    progress.send(ScanEvent::AccountStarted {
        account_id: identity.account_id.clone(),
        name,
    });
    let regions = match ec2::enabled_regions(config).await {
        Ok(r) => r,
        Err(e) => {
            tracing::warn!(error = %e, "could not list regions");
            let reason = format!("list regions: {e}");
            return progress.skip_account(identity.account_id, reason);
        }
    };

    // Skip regions Resource Explorer knows to be empty: ask the
    // organization-wide aggregator about this account, else the account's
    // own aggregator. Without either, scan every enabled region.
    let pruned = match org_explorer {
        Some(e) => {
            e.regions_with_resources(Some(&identity.account_id), &regions).await
        }
        None => match explorer::Explorer::discover(config).await {
            Some(e) => e.regions_with_resources(None, &regions).await,
            None => None,
        },
    };
    let mut skipped: Vec<Region> = Vec::new();
    let regions = match pruned {
        Some(active) => {
            skipped = regions
                .iter()
                .filter(|r| !active.contains(r))
                .cloned()
                .collect();
            active
        }
        None => regions,
    };
    let account = identity.account_id.clone();
    progress
        .scan_regions(
            &account,
            regions,
            skipped,
            REGION_CONCURRENCY,
            |region| {
                let config = config.clone();
                let identity = identity.clone();
                async move { scan_region(&config, identity, region).await }
            },
        )
        .await
}

/// Run every collector for one region. Collectors that do not depend on
/// earlier results run concurrently; the rest run once those finish. A
/// failed collector marks the region partial; all failing marks it failed.
/// Nothing is dropped silently.
#[tracing::instrument(skip_all, fields(account = %identity.account_id, region = %region))]
async fn scan_region(
    config: &SdkConfig,
    identity: accounts::CallerIdentity,
    region: Region,
) -> (Collected, TargetStatus) {
    let ctx = collect::RegionContext {
        config: config
            .to_builder()
            .region(aws_config::Region::new(region.to_string()))
            .build(),
        identity,
        region,
    };
    collect::all().run(ctx).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_without_a_region_is_refused_before_any_call() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let err = rt
            .block_on(
                Credential(SdkConfig::builder().build())
                    .scan(&Options::default(), &Progress::default()),
            )
            .unwrap_err();
        assert!(matches!(err, ScanError::NoRegion));
        assert!(err.to_string().contains("us-gov-west-1"));
    }
}
