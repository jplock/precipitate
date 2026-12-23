//! Domain types shared by the scanner, store, sizing engine and TUI.

mod arn_map;
pub use arn_map::{ArnMap, DuplicateArn, HasArn};

mod names;
pub use names::{
    AccountId, Arn, EnvName, PairKey, Region, ScanId, UnknownName, WorkloadName,
};

pub mod body;
pub mod profile;
pub mod scan;

pub use body::Body;
pub use profile::Profile;
pub use scan::{
    Provider, Relationship, Resource, ResourceKind, ResourceMap, Scan,
    ScanTarget,
};

mod disposition;
pub use disposition::Disposition;

mod workload;
pub use workload::{
    GroupingConfig, GroupingSignal, MemberMap, WorkloadFolds, WorkloadMember,
};

mod progress;
pub use progress::ScanEvent;
