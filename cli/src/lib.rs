//! ldctl: command-line client for the liquid-democracy dApp on Freenet.
//! The pure parts (key files, name lookup, record building, output) are
//! unit-tested natively; `node` is the only module that talks to a node.

pub mod keys;
pub mod lookup;
pub mod node;
pub mod ops;
pub mod render;
