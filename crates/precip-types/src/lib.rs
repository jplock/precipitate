//! Domain types shared by the scanner, store, sizing engine and TUI.

mod names;
pub use names::{
    AccountId, Arn, EnvName, PairKey, Region, UnknownName, WorkloadName,
};

pub mod body;
pub mod profile;
pub mod scan;

pub use body::Body;
pub use profile::Profile;
pub use scan::{
    DuplicateArn, Provider, Relationship, Resource, ResourceKind, ResourceMap,
    Scan, ScanTarget, resource_map,
};

mod disposition;
pub use disposition::Disposition;

mod workload;
pub use workload::{
    GroupingConfig, GroupingSignal, MemberMap, WorkloadMember, fold_chain,
    folded, member_map,
};

mod progress;
pub use progress::ScanEvent;
