// SPDX-License-Identifier: AGPL-3.0-only
//! The time budget (19 §2.1, `PH-RDM-002`): **RDM must never disturb DMX.**
//!
//! RDM is sent only in the gap after a DMX frame, less a safety margin. A
//! transaction is started only if its worst case fits in what is left of the
//! gap: the request, the whole response timeout, the longest answer the
//! standard allows, and the gap before the line is free again. That is strict
//! — a full universe at 44 Hz leaves no gap at all, and RDM waits — but it is
//! what makes "never" true. The worst case is also measured, and a line that
//! turns out slower than the arithmetic raises it.
//!
//! On top of that, [`BudgetMode`] limits the rate.

use std::collections::VecDeque;

use crate::packet::{CommandClass, Packet};
use crate::pid;

/// How much RDM a line may carry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BudgetMode {
    /// None.
    Off,
    /// Ten transactions a second: enough to notice a new fixture.
    #[default]
    Background,
    /// A hundred a second.
    Active,
    /// As many as the gap holds: for load-in, started by the operator.
    Burst,
}

impl BudgetMode {
    /// Transactions a second; `None` is no limit but the gap.
    #[must_use]
    pub const fn per_second(self) -> Option<f64> {
        match self {
            Self::Off => Some(0.0),
            Self::Background => Some(10.0),
            Self::Active => Some(100.0),
            Self::Burst => None,
        }
    }
}

/// `Burst` was asked for while playbacks are running, without confirmation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BurstNeedsConfirmation;

/// Line timings, in microseconds.
///
/// The defaults are E1.20's controller timings as commonly implemented; they
/// are to be checked against the standard's tables before the hardware tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RdmTiming {
    /// The break before a request.
    pub break_us: u32,
    /// The mark after the break.
    pub mab_us: u32,
    /// One slot at 250 kbaud.
    pub slot_us: u32,
    /// How long to wait for a response to begin.
    pub response_timeout_us: u32,
    /// How long a discovery branch's answer may take, from the end of the
    /// request.
    pub discovery_window_us: u32,
    /// The gap after a transaction before the line is used again.
    pub inter_packet_us: u32,
}

impl Default for RdmTiming {
    fn default() -> Self {
        Self {
            break_us: 176,
            mab_us: 12,
            slot_us: 44,
            response_timeout_us: 2800,
            discovery_window_us: 5800,
            inter_packet_us: 176,
        }
    }
}

/// The longest message: a header and 231 bytes of data, with checksum.
pub const MAX_MESSAGE: usize = 257;

/// What a transaction is, for timing: each kind is measured separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A discovery branch: its answer comes in a window.
    Branch,
    /// A request that is answered.
    Command,
    /// A broadcast: never answered.
    Broadcast,
}

impl Kind {
    /// The kind of a request.
    #[must_use]
    pub fn of(request: &Packet) -> Self {
        if request.command_class == CommandClass::Discovery
            && request.pid == pid::DISC_UNIQUE_BRANCH
        {
            Self::Branch
        } else if request.destination.is_broadcast() {
            Self::Broadcast
        } else {
            Self::Command
        }
    }
}

impl RdmTiming {
    /// A message of `bytes` on the line, with its break and mark.
    #[must_use]
    pub fn packet_us(&self, bytes: usize) -> u32 {
        let slots = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.break_us + self.mab_us + self.slot_us.saturating_mul(slots)
    }

    /// The longest a transaction can take, by the arithmetic.
    #[must_use]
    pub fn worst_case_us(&self, request: &Packet) -> u32 {
        let sent = self.packet_us(request.data.len().min(crate::packet::MAX_PDL) + 26);
        let wait = match Kind::of(request) {
            Kind::Branch => self.discovery_window_us,
            Kind::Command => self.response_timeout_us + self.packet_us(MAX_MESSAGE),
            Kind::Broadcast => 0,
        };
        sent + wait + self.inter_packet_us
    }
}

/// How many recent transactions of each kind the measured worst case covers.
const MEASURED: usize = 64;

/// The budget of one line.
#[derive(Clone, Debug)]
pub struct RdmBudget {
    mode: BudgetMode,
    /// The safety margin, as a fraction of the frame period: 15%.
    pub margin: f64,
    tokens: f64,
    last: Option<f64>,
    measured: VecDeque<(Kind, u32)>,
}

impl Default for RdmBudget {
    fn default() -> Self {
        Self::new(BudgetMode::default())
    }
}

impl RdmBudget {
    /// A budget in `mode`.
    #[must_use]
    pub fn new(mode: BudgetMode) -> Self {
        Self {
            mode,
            margin: 0.15,
            tokens: 1.0,
            last: None,
            measured: VecDeque::new(),
        }
    }

    /// The mode.
    #[must_use]
    pub const fn mode(&self) -> BudgetMode {
        self.mode
    }

    /// Change the mode. `Burst` while playbacks run needs the operator to
    /// confirm, because it is the one mode that uses the whole gap.
    ///
    /// # Errors
    /// [`BurstNeedsConfirmation`].
    pub fn set_mode(
        &mut self,
        mode: BudgetMode,
        playing: bool,
        confirmed: bool,
    ) -> Result<(), BurstNeedsConfirmation> {
        if mode == BudgetMode::Burst && playing && !confirmed {
            return Err(BurstNeedsConfirmation);
        }
        self.mode = mode;
        Ok(())
    }

    /// The time after a DMX frame that RDM may use: the period, less the
    /// frame, less the margin. Negative when the frame leaves no room.
    #[must_use]
    pub fn gap_us(&self, period_us: u32, dmx_frame_us: u32) -> i64 {
        let margin = (f64::from(period_us) * self.margin).ceil();
        // The margin is a fraction of a u32, so it fits an i64 exactly.
        #[allow(clippy::cast_possible_truncation)]
        let margin = margin as i64;
        i64::from(period_us) - i64::from(dmx_frame_us) - margin
    }

    /// Let the rate limit catch up to `now`, in seconds. The bucket holds a
    /// tenth of a second's worth, or the time since the last tick's if that is
    /// longer, and at least one.
    pub fn refill(&mut self, now: f64) {
        let Some(rate) = self.mode.per_second() else {
            return;
        };
        let dt = self.last.map_or(0.0, |last| (now - last).max(0.0));
        self.last = Some(now);
        self.tokens = (self.tokens + rate * dt).min((rate * dt.max(0.1)).max(1.0));
        if rate <= 0.0 {
            self.tokens = 0.0;
        }
    }

    /// Whether the rate limit allows one more transaction now; if so, it is
    /// counted.
    pub fn spend(&mut self) -> bool {
        if self.mode.per_second().is_none() {
            return true;
        }
        // Within rounding of a whole token is a token: tick times are sums
        // of floating-point periods.
        if self.tokens >= 1.0 - 1e-9 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Record how long a transaction took.
    pub fn observe(&mut self, kind: Kind, took_us: u32) {
        self.measured.push_back((kind, took_us));
        while self.measured.len() > 3 * MEASURED {
            self.measured.pop_front();
        }
    }

    /// The worst case for a request: the arithmetic's, or the longest
    /// recently measured of its kind, whichever is longer.
    #[must_use]
    pub fn worst_case_us(&self, timing: &RdmTiming, request: &Packet) -> u32 {
        let kind = Kind::of(request);
        let measured = self
            .measured
            .iter()
            .rev()
            .filter(|(k, _)| *k == kind)
            .take(MEASURED)
            .map(|(_, us)| *us)
            .max()
            .unwrap_or(0);
        timing.worst_case_us(request).max(measured)
    }
}
