// SPDX-License-Identifier: AGPL-3.0-only
//! **ANSI E1.31 (sACN): streaming DMX over IP.**
//!
//! AGPL-3.0-only and standalone — no dependencies beyond `std`. sACN is a public
//! standard, and wide adoption of a correct implementation removes
//! interoperability failures that everyone otherwise works around privately.
//!
//! # The parts implementations get wrong
//!
//! * **Sequence numbers wrap.** The comparison is `(int8)(incoming - last)` in
//!   wrapping arithmetic. A plain integer compare drops every packet for the
//!   rest of a show the first time the counter passes 255, about six seconds in
//!   at 44 Hz. See [`packet::sequence_accepted`].
//! * **The multicast address is derived from the universe**, high byte then low:
//!   `239.255.<hi>.<lo>`. See [`multicast_address`].
//! * **Priority zero means "do not use"**, not "lowest priority".
//! * **The DMP value count includes the start code**, so a full universe
//!   declares 513 values, not 512.
//!
//! Each is a one-line mistake that produces a system which works on the bench
//! and fails in a venue, usually against one manufacturer's receiver.

pub mod discovery;
pub mod error;
pub mod packet;
pub mod receiver;
pub mod source;

pub use discovery::DiscoveryPacket;
pub use error::{Result, SacnError};
pub use packet::{Cid, DataPacket, SyncPacket, sequence_accepted};
pub use receiver::{Received, Receiver, SourceInfo};
pub use source::{Source, multicast_address};

/// Lowest legal universe.
pub const MIN_UNIVERSE: u16 = 1;
/// Highest legal universe for data. 64000–65535 are reserved by the standard.
pub const MAX_UNIVERSE: u16 = 63_999;
/// The port every E1.31 implementation uses.
pub const PORT: u16 = 5568;

/// Whether a universe number may carry data.
#[must_use]
pub fn is_valid_universe(u: u16) -> bool {
    (MIN_UNIVERSE..=MAX_UNIVERSE).contains(&u)
}
