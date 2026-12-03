//! Liquid democracy on Freenet: the state model shared by the group contract,
//! the identity delegate, the UI and the CLI.

pub mod join;
pub mod model;
pub mod resolve;
pub mod state;

pub use join::JoinCode;
pub use model::*;
pub use resolve::{tally, Outcome, Resolution, Tally};
pub use state::{GroupDelta, GroupState};
