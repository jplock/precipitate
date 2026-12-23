//! Files for the people who do not open the tool: CSV for spreadsheets,
//! JSON for other programs, and an iCalendar feed of the migration dates.

use precip_engine::schedule::Schedule;
use precip_engine::sizing::inputs::{
    NotCounted, NotSized, SizedInstance, SizingInputs,
};
use precip_engine::sizing::{Assumptions, Sizing, WorkloadDemand};
use precip_types::Profile;

use crate::WorkloadSummary;

/// CSV text, built a row at a time.
struct Csv(String);

impl Csv {
    fn new(header: &[&str]) -> Self {
        Self(header.join(",") + "\n")
    }

    fn row(&mut self, fields: &[String]) {
        let row: Vec<String> = fields.iter().map(|f| Self::field(f)).collect();
        self.0.push_str(&row.join(","));
        self.0.push('\n');
    }

    fn field(text: &str) -> String {
        if text.contains([',', '"', '\n']) {
            format!("\"{}\"", text.replace('"', "\"\""))
        } else {
            text.to_string()
        }
    }
}

/// The workload and environment pairs of a scan.
#[derive(Debug, Clone, Copy)]
pub struct WorkloadsExport<'a>(pub &'a [WorkloadSummary]);

impl WorkloadsExport<'_> {
    pub fn csv(&self) -> String {
        let mut csv = Csv::new(&[
            "workload",
            "environment",
            "disposition",
            "resources",
            "accounts",
            "regions",
        ]);
        for w in self.0 {
            csv.row(&[
                w.pair.workload.to_string(),
                w.pair.environment.to_string(),
                w.disposition.to_string(),
                w.resources.to_string(),
                w.accounts.join(" "),
                w.regions.join(" "),
            ]);
        }
        csv.0
    }

    pub fn json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self.0)
    }
}

#[derive(serde::Serialize)]
struct SizingReport<'a> {
    profile: &'a Profile,
    assumptions: &'a Assumptions,
    result: &'a Sizing,
    /// Whether every instance that can move is in the count. When
    /// false, the sled and rack counts are a lower bound.
    complete: bool,
    by_workload: &'a [WorkloadDemand],
    not_sized_by_strategy: &'a [NotSized],
    not_counted: &'a NotCounted,
    instances: &'a [SizedInstance],
}

/// A sizing result with everything it was computed from.
#[derive(Debug, Clone, Copy)]
pub struct SizingExport<'a> {
    pub profile: &'a Profile,
    pub assumptions: &'a Assumptions,
    pub result: &'a Sizing,
    pub inputs: &'a SizingInputs,
}

impl SizingExport<'_> {
    /// One row per instance, with how it fits and whether it is in the
    /// sled count.
    pub fn csv(&self) -> String {
        let outcomes = self.result.outcomes();
        let mut csv = Csv::new(&[
            "workload",
            "environment",
            "disposition",
            "name",
            "instance_type",
            "architecture",
            "vcpus",
            "memory_gib",
            "disk_gib",
            "volumes",
            "stopped",
            "fit",
            "in_sled_count",
            "account_id",
            "region",
            "arn",
        ]);
        for i in &self.inputs.instances {
            csv.row(&[
                i.pair.workload.to_string(),
                i.pair.environment.to_string(),
                i.disposition.to_string(),
                i.name.clone(),
                i.instance_type.clone(),
                i.architecture.to_string(),
                i.vcpus.to_string(),
                i.memory_gib.to_string(),
                i.disk_gib.to_string(),
                i.volumes.to_string(),
                i.stopped.to_string(),
                i.fit.to_string(),
                outcomes.of(&i.arn).as_str().to_string(),
                i.account_id.to_string(),
                i.region.to_string(),
                i.arn.to_string(),
            ]);
        }
        csv.0
    }

    pub fn json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(&SizingReport {
            profile: self.profile,
            assumptions: self.assumptions,
            result: self.result,
            complete: self.result.is_complete(),
            by_workload: &WorkloadDemand::by_pair(
                &self.inputs.instances,
                self.result,
            ),
            not_sized_by_strategy: &self.inputs.not_sized,
            not_counted: &self.inputs.not_counted,
            instances: &self.inputs.instances,
        })
    }
}

/// The migration calendar.
#[derive(Debug, Clone, Copy)]
pub struct ScheduleExport<'a>(pub &'a Schedule);

impl ScheduleExport<'_> {
    pub fn csv(&self) -> String {
        let mut csv = Csv::new(&[
            "start",
            "end",
            "wave",
            "workload",
            "environment",
            "state",
            "reason",
            "alternatives",
        ]);
        for s in &self.0.slots {
            csv.row(&[
                s.date.to_string(),
                s.end.to_string(),
                s.wave.to_string(),
                s.pair.workload.to_string(),
                s.pair.environment.to_string(),
                s.state_label().to_string(),
                s.reason(),
                s.alternatives
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(" "),
            ]);
        }
        csv.0
    }

    pub fn json(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string_pretty(self.0)
    }

    /// An iCalendar feed: one all-day event per migration, agreed dates
    /// as confirmed and proposed ones as tentative, so owners can
    /// subscribe.
    pub fn ics(&self, calendar_name: &str, stamp: jiff::Timestamp) -> String {
        let day = |d: jiff::civil::Date| d.strftime("%Y%m%d").to_string();
        let stamp = stamp.strftime("%Y%m%dT%H%M%SZ").to_string();
        let mut out = String::new();
        out.push_str("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//precip//migration calendar//EN\r\n");
        out.push_str(&format!(
            "X-WR-CALNAME:{}\r\n",
            Self::text(calendar_name)
        ));
        for s in &self.0.slots {
            let after_end = s.end.tomorrow().unwrap_or(s.end);
            let state = if s.agreed { "agreed" } else { "proposed" };
            out.push_str("BEGIN:VEVENT\r\n");
            out.push_str(&format!(
                "UID:{}-{}@precip\r\n",
                Self::uid_part(s.pair.workload.as_str()),
                Self::uid_part(s.pair.environment.as_str())
            ));
            out.push_str(&format!("DTSTAMP:{stamp}\r\n"));
            out.push_str(&format!("DTSTART;VALUE=DATE:{}\r\n", day(s.date)));
            out.push_str(&format!("DTEND;VALUE=DATE:{}\r\n", day(after_end)));
            out.push_str(&format!(
                "SUMMARY:{}\r\n",
                Self::text(&format!("Migrate {} ({state})", s.pair))
            ));
            out.push_str(&format!(
                "DESCRIPTION:{}\r\n",
                Self::text(&format!("Wave {}. {}.", s.wave, s.reason()))
            ));
            out.push_str(if s.agreed {
                "STATUS:CONFIRMED\r\n"
            } else {
                "STATUS:TENTATIVE\r\n"
            });
            out.push_str("END:VEVENT\r\n");
        }
        out.push_str("END:VCALENDAR\r\n");
        out
    }

    /// Text made safe for an iCalendar value.
    fn text(text: &str) -> String {
        text.replace('\\', "\\\\")
            .replace(';', "\\;")
            .replace(',', "\\,")
            .replace('\n', "\\n")
    }

    /// A name made safe for an iCalendar UID. Every byte other than an
    /// ASCII letter or digit is percent-encoded, so distinct names never
    /// collide and the `-` between the parts stays unambiguous.
    fn uid_part(text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for b in text.bytes() {
            if b.is_ascii_alphanumeric() {
                out.push(char::from(b));
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::date;
    use precip_engine::schedule::Placement;
    use precip_engine::schedule::Slot;

    #[test]
    fn uids_differ_for_names_that_differ_only_in_punctuation() {
        assert_eq!(ScheduleExport::uid_part("shop"), "shop");
        assert_ne!(
            ScheduleExport::uid_part("a.b"),
            ScheduleExport::uid_part("a-b")
        );
        assert_eq!(ScheduleExport::uid_part("a-b"), "a%2Db");
    }

    #[test]
    fn csv_quotes_only_what_needs_it() {
        assert_eq!(Csv::field("plain"), "plain");
        assert_eq!(Csv::field("has, comma"), "\"has, comma\"");
        assert_eq!(Csv::field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }

    #[test]
    fn ics_has_one_all_day_event_per_slot() {
        let schedule = Schedule {
            slots: vec![Slot {
                pair: precip_types::PairKey::new("shop", "prod"),
                wave: 1,
                date: date(2026, 11, 7),
                end: date(2026, 11, 8),
                weight: 1,
                agreed: true,
                placement: Placement::Agreed,
                reopened: None,
                alternatives: Vec::new(),
            }],
            ..Default::default()
        };
        let ics = ScheduleExport(&schedule)
            .ics("acme", "2026-10-14T12:00:00Z".parse().unwrap());
        assert!(ics.contains("DTSTART;VALUE=DATE:20261107\r\n"));
        assert!(
            ics.contains("DTEND;VALUE=DATE:20261109\r\n"),
            "the day after the last day"
        );
        assert!(ics.contains("STATUS:CONFIRMED"));
        assert!(ics.contains("SUMMARY:Migrate shop / prod (agreed)"));
        assert_eq!(ics.matches("BEGIN:VEVENT").count(), 1);
    }
}
