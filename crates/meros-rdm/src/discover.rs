// SPDX-License-Identifier: AGPL-3.0-only
//! Discovery (19 §2.2): a binary search of the UID space, one transaction at
//! a time, so the controller can fit it into the gaps between DMX frames.
//!
//! ```text
//! branch(lower, upper):
//!     nothing            -> empty; done
//!     one clean answer   -> inside the branch: mute it, then ask the branch again
//!                           outside it: a collision that decoded; split
//!     anything else      -> a collision; split in half
//! ```
//!
//! **Full** discovery un-mutes everything first. **Incremental** discovery
//! does not: every device found before is still muted, so a sweep of the whole
//! range costs one transaction when nothing is new, and a few more to find the
//! fixture just plugged in. That is what makes background discovery viable.
//!
//! Two misbehaviours are caught, not trusted:
//! * A device that does not mute answers every branch it is in. Once muted
//!   twice and still answering, it is reported and searched around.
//! * Two devices sharing a UID answer a mute together; the answer is garbled
//!   and both are reported as a conflict.

use std::collections::BTreeSet;

use crate::discovery::{branch, decode_response, mute};
use crate::packet::{CommandClass, Packet};
use crate::pid;
use crate::uid::RdmUid;

/// The whole UID space.
pub const FULL_RANGE: (u64, u64) = (0, 0xFFFF_FFFF_FFFF);

/// A device being muted, and the branch it was found in.
#[derive(Clone, Copy, Debug)]
struct Muting {
    uid: RdmUid,
    range: (u64, u64),
    tries: u8,
}

/// Discovery on one line.
#[derive(Clone, Debug, Default)]
pub struct Discovery {
    stack: Vec<(u64, u64)>,
    unmute: bool,
    muting: Option<Muting>,
    muted: BTreeSet<RdmUid>,
    remuted: BTreeSet<RdmUid>,
    /// Every device found since the last full discovery.
    pub known: BTreeSet<RdmUid>,
    /// Devices found in this sweep.
    pub found: BTreeSet<RdmUid>,
    /// Devices that answer after being muted.
    pub non_muting: BTreeSet<RdmUid>,
    /// UIDs more than one device answers to.
    pub conflicts: BTreeSet<RdmUid>,
    /// Transactions in this sweep.
    pub transactions: u64,
    new: Vec<RdmUid>,
}

/// Split a branch in half; the lower half is searched first.
fn split(stack: &mut Vec<(u64, u64)>, (lo, hi): (u64, u64)) {
    if lo < hi {
        let mid = lo + (hi - lo) / 2;
        stack.push((mid + 1, hi));
        stack.push((lo, mid));
    }
}

impl Discovery {
    /// Start a full discovery: everything is un-muted and found again.
    pub fn full(&mut self) {
        *self = Self {
            stack: vec![FULL_RANGE],
            unmute: true,
            ..Self::default()
        };
    }

    /// Start an incremental discovery: only what is not muted answers.
    pub fn incremental(&mut self) {
        if self.running() {
            return;
        }
        self.stack = vec![FULL_RANGE];
        self.found.clear();
        self.remuted.clear();
        self.transactions = 0;
    }

    /// Whether a sweep is under way.
    #[must_use]
    pub fn running(&self) -> bool {
        self.unmute || self.muting.is_some() || !self.stack.is_empty()
    }

    /// The next request of the sweep.
    #[must_use]
    pub fn next(&self) -> Option<Packet> {
        if self.unmute {
            return Some(mute(RdmUid::ALL, false));
        }
        if let Some(m) = self.muting {
            return Some(mute(m.uid, true));
        }
        let &(lo, hi) = self.stack.last()?;
        Some(branch(RdmUid::from_u64(lo), RdmUid::from_u64(hi)))
    }

    /// Devices found since last asked: new to this discovery, not seen before.
    pub fn take_new(&mut self) -> Vec<RdmUid> {
        std::mem::take(&mut self.new)
    }

    /// Estimated transactions for a full discovery of `devices`. Each device
    /// is found by a branch and muted, and splitting the collisions above
    /// them costs about two more branches each.
    #[must_use]
    pub fn estimate(devices: usize) -> u64 {
        4 * u64::try_from(devices).unwrap_or(u64::MAX / 8) + 2
    }

    /// What came back for the request [`Discovery::next`] gave.
    pub fn answer(&mut self, reply: Option<&[u8]>) {
        self.transactions += 1;
        if std::mem::take(&mut self.unmute) {
            return;
        }
        if let Some(m) = self.muting.take() {
            self.muted(m, reply);
            return;
        }
        let Some((lo, hi)) = self.stack.pop() else {
            return;
        };
        let Some(reply) = reply else {
            return;
        };
        match decode_response(reply) {
            Ok(uid) if (lo..=hi).contains(&uid.to_u64()) => {
                let muted = self.muted.contains(&uid);
                if self.non_muting.contains(&uid) || (muted && self.remuted.contains(&uid)) {
                    self.non_muting.insert(uid);
                    let u = uid.to_u64();
                    if u < hi {
                        self.stack.push((u + 1, hi));
                    }
                    if u > lo {
                        self.stack.push((lo, u - 1));
                    }
                } else {
                    // Muted before and answering again: it may have been
                    // power-cycled. Mute it once more before judging it.
                    if muted {
                        self.remuted.insert(uid);
                    }
                    self.muting = Some(Muting {
                        uid,
                        range: (lo, hi),
                        tries: 0,
                    });
                }
            }
            // A single UID that answers garbled: two devices share it.
            _ if lo == hi => {
                self.conflicts.insert(RdmUid::from_u64(lo));
            }
            _ => split(&mut self.stack, (lo, hi)),
        }
    }

    fn muted(&mut self, m: Muting, reply: Option<&[u8]>) {
        let Some(reply) = reply else {
            if m.tries == 0 {
                self.muting = Some(Muting { tries: 1, ..m });
            } else {
                // Nobody by that UID: the clean answer was a collision.
                split(&mut self.stack, m.range);
            }
            return;
        };
        let clean = Packet::decode(reply).is_ok_and(|p| {
            p.source == m.uid
                && p.pid == pid::DISC_MUTE
                && p.command_class == CommandClass::DiscoveryResponse
        });
        if !clean {
            self.conflicts.insert(m.uid);
        }
        self.muted.insert(m.uid);
        self.found.insert(m.uid);
        if self.known.insert(m.uid) {
            self.new.push(m.uid);
        }
        self.stack.push(m.range);
    }
}
