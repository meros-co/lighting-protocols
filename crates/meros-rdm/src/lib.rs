// SPDX-License-Identifier: AGPL-3.0-only
//! **ANSI E1.20 (RDM): Remote Device Management on the DMX line.**
//!
//! AGPL-3.0-only and standalone. RDM is consistently underestimated and badly
//! implemented across the industry; an open, tested implementation is a public
//! good.
//!
//! # The parts implementations get wrong
//!
//! * **The answer to a discovery branch is not an RDM message.** It is the
//!   encoded form in [`discovery`], and a collision can decode cleanly. The
//!   checksum is checked, and then the UID must be inside the branch asked.
//! * **A found device must be muted** before discovery goes on, or it answers
//!   every branch after.
//! * **The message count is a promise.** A responder with queued messages
//!   says so in every response; unread, the status changes are lost.
//! * **Long answers overflow.** `ACK_OVERFLOW` means "ask again for the rest",
//!   and the pieces are joined.

pub mod budget;
pub mod controller;
pub mod discover;
pub mod discovery;
pub mod packet;
pub mod params;
pub mod pid;
pub mod responder;
pub mod uid;

pub use budget::{BudgetMode, RdmBudget, RdmTiming};
pub use controller::{Completed, Controller, Outcome, RdmLine, Request};
pub use discover::Discovery;
pub use packet::{CommandClass, NackReason, Packet, RdmError, ResponseType};
pub use responder::{Responder, SimLine};
pub use uid::RdmUid;
