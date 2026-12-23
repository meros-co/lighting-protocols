// SPDX-License-Identifier: MIT
//! The controller: requests, discovery and the time budget, one line at a
//! time.
//!
//! Each tick the controller is given the frame period and how long the DMX
//! frame took, and fills what is left with transactions, in this order:
//!
//! 1. the rest of an answer that overflowed, so the pieces are not interleaved,
//!    and a request whose reply was lost;
//! 2. queued messages, whenever a device says it has some — before other work,
//!    or status changes are lost — up to [`MAX_MESSAGES`] of one device's;
//! 3. requests whose `ACK_TIMER` has run out;
//! 4. requests, in the order submitted;
//! 5. discovery.
//!
//! A lost or garbled reply is asked for again, up to [`MAX_TRIES`] times in
//! all, where asking twice does no harm: a GET that reads, and the few SETs
//! that only set a value. A request that acts, and the collecting of messages
//! a device hands over once, go once.
//!
//! A device that fails three requests in a row is marked absent, never
//! forgotten; one answer brings it back.
//!
//! A device that always has more to say, or always asks for more time, cannot
//! hold a request or the line: an answer is [`MAX_EXCHANGES`] exchanges at
//! most, no wait is longer than [`MAX_WAIT`], and a device with more than
//! [`MAX_MESSAGES`] queued messages gives the rest in later turns, after the
//! work that was waiting.

use std::collections::{BTreeMap, VecDeque};

use crate::budget::{Kind, RdmBudget, RdmTiming};
use crate::discover::Discovery;
use crate::packet::{ALL_SUB_DEVICES, CommandClass, NackReason, Packet, ROOT, ResponseType};
use crate::pid;
use crate::uid::RdmUid;

/// Failures in a row that mark a device absent.
pub const ABSENT_AFTER: u32 = 3;

/// The most times a request is sent before its lost or garbled reply is a
/// failure. A device already absent is tried once.
pub const MAX_TRIES: u32 = 3;

/// The most exchanges one try takes, its overflowed pieces and its waits
/// together, before it is given up as [`Outcome::Corrupt`].
pub const MAX_EXCHANGES: u32 = 16;

/// The longest an `ACK_TIMER` is waited out, in seconds.
pub const MAX_WAIT: f64 = 5.0;

/// The most queued messages fetched from one device before other waiting work
/// goes.
pub const MAX_MESSAGES: u32 = 16;

/// The discovery transactions that go between two such turns, while discovery
/// is running.
const DISCOVERY_SHARE: usize = 16;

/// One exchange on the line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exchange {
    /// What came back, if anything.
    pub reply: Option<Vec<u8>>,
    /// How long the line was busy, in microseconds.
    pub took_us: u32,
}

/// A line that carries RDM: an interface line that can carry RDM, or a
/// simulated one.
pub trait RdmLine {
    /// Send a request and wait for the answer, or its timeout.
    fn transact(&mut self, request: &[u8]) -> Exchange;
}

/// A request to a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    /// The caller's reference, returned with the result.
    pub tag: u64,
    /// The device, or a broadcast.
    pub to: RdmUid,
    /// The sub-device; zero for the root.
    pub sub_device: u16,
    /// Get or set.
    pub class: CommandClass,
    /// The parameter.
    pub pid: u16,
    /// Its data.
    pub data: Vec<u8>,
}

impl Request {
    /// A GET to the root device.
    #[must_use]
    pub fn get(tag: u64, to: RdmUid, pid: u16, data: Vec<u8>) -> Self {
        Self {
            tag,
            to,
            sub_device: ROOT,
            class: CommandClass::Get,
            pid,
            data,
        }
    }

    /// A SET to the root device.
    #[must_use]
    pub fn set(tag: u64, to: RdmUid, pid: u16, data: Vec<u8>) -> Self {
        Self {
            class: CommandClass::Set,
            ..Self::get(tag, to, pid, data)
        }
    }

    fn packet(&self) -> Packet {
        Packet {
            sub_device: self.sub_device,
            ..Packet::request(self.class, self.to, self.pid, self.data.clone())
        }
    }
}

/// How a request ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Done; the data, with any overflowed pieces joined.
    Ack(Vec<u8>),
    /// Refused.
    Nack(NackReason),
    /// No answer, on the last try if it was tried again.
    Timeout,
    /// An answer that could not be read, was not an answer to this, or never
    /// ended.
    Corrupt,
    /// A broadcast: sent, and never answered.
    Sent,
}

/// A finished request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completed {
    /// The request.
    pub request: Request,
    /// How it ended.
    pub outcome: Outcome,
}

/// How a device is answering.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Health {
    /// Failed requests, ever: one each, however often it was tried.
    pub comms_errors: u32,
    /// Failed requests in a row.
    pub consecutive: u32,
    /// Not answering: three failures in a row.
    pub absent: bool,
}

/// What a tick did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TickReport {
    /// The gap the tick had, in microseconds.
    pub gap_us: i64,
    /// Transactions sent.
    pub transactions: u32,
    /// Line time they took, in microseconds.
    pub used_us: u32,
    /// Work was waiting that did not fit in the gap.
    pub starved: bool,
}

#[derive(Clone, Debug)]
struct Job {
    request: Request,
    collected: Vec<u8>,
    exchanges: u32,
    /// Replies lost so far.
    lost: u32,
    /// The answer now arriving may be the rest of one whose start was lost:
    /// let it finish, then ask from the start.
    stale: bool,
}

impl Request {
    /// Whether sending this twice is the same as sending it once.
    fn repeatable(&self) -> bool {
        match self.class {
            // A device hands each of these over once: asking again gets the
            // next, and hides that one was lost.
            CommandClass::Get => !matches!(self.pid, pid::QUEUED_MESSAGE | pid::STATUS_MESSAGES),
            CommandClass::Set => matches!(
                self.pid,
                pid::IDENTIFY_DEVICE
                    | pid::DMX_START_ADDRESS
                    | pid::DEVICE_LABEL
                    | pid::DMX_PERSONALITY
            ),
            _ => false,
        }
    }
}

/// Where the next transaction comes from.
#[derive(Clone, Copy, Debug)]
enum Source {
    Overflow,
    Drain,
    Deferred(usize),
    Queue,
    Discovery,
}

/// The controller of one line.
#[derive(Clone, Debug)]
pub struct Controller {
    /// The controller's own UID.
    pub uid: RdmUid,
    /// Line timings.
    pub timing: RdmTiming,
    /// The time budget.
    pub budget: RdmBudget,
    /// Discovery.
    pub discovery: Discovery,
    transaction: u8,
    overflow: Option<Job>,
    /// Devices with queued messages, and how many of each this turn has
    /// fetched.
    drains: VecDeque<(RdmUid, u32)>,
    /// Devices whose turn is over with messages left, and how many
    /// transactions of other work go before their next.
    rested: VecDeque<(RdmUid, usize)>,
    deferred: Vec<(f64, Job)>,
    queue: VecDeque<Job>,
    completed: Vec<Completed>,
    messages: Vec<(RdmUid, Packet)>,
    health: BTreeMap<RdmUid, Health>,
}

impl Controller {
    /// A controller with the given UID.
    #[must_use]
    pub fn new(uid: RdmUid) -> Self {
        Self {
            uid,
            timing: RdmTiming::default(),
            budget: RdmBudget::default(),
            discovery: Discovery::default(),
            transaction: 0,
            overflow: None,
            drains: VecDeque::new(),
            rested: VecDeque::new(),
            deferred: Vec::new(),
            queue: VecDeque::new(),
            completed: Vec::new(),
            messages: Vec::new(),
            health: BTreeMap::new(),
        }
    }

    /// Queue a request.
    pub fn submit(&mut self, request: Request) {
        self.queue.push_back(Job {
            request,
            collected: Vec::new(),
            exchanges: 0,
            lost: 0,
            stale: false,
        });
    }

    /// Requests not yet finished. Queued messages are not counted: a device
    /// with more than [`MAX_MESSAGES`] still has some to give when this
    /// reaches zero, so go on ticking, and taking [`Self::take_messages`],
    /// rather than stop here.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.queue.len() + self.deferred.len() + usize::from(self.overflow.is_some())
    }

    /// Finished requests, since last asked.
    pub fn take_completed(&mut self) -> Vec<Completed> {
        std::mem::take(&mut self.completed)
    }

    /// Queued messages collected from devices, since last asked.
    pub fn take_messages(&mut self) -> Vec<(RdmUid, Packet)> {
        std::mem::take(&mut self.messages)
    }

    /// How a device is answering.
    #[must_use]
    pub fn health(&self, uid: RdmUid) -> Health {
        self.health.get(&uid).copied().unwrap_or_default()
    }

    /// Start a rested device's next turn, if the work it waited for has gone
    /// or there is no other.
    fn wake(&mut self, now: f64) {
        let idle = self.queue.is_empty()
            && !self.discovery.running()
            && !self.deferred.iter().any(|(due, _)| *due <= now);
        let next = self.rested.iter().position(|(_, left)| *left == 0);
        let next = next.or((idle && !self.rested.is_empty()).then_some(0));
        if let Some((uid, _)) = next.and_then(|i| self.rested.remove(i)) {
            self.drains.push_back((uid, 0));
        }
    }

    fn source(&mut self, now: f64) -> Option<Source> {
        if self.drains.is_empty() {
            self.wake(now);
        }
        if self.overflow.is_some() {
            return Some(Source::Overflow);
        }
        if !self.drains.is_empty() {
            return Some(Source::Drain);
        }
        if let Some(i) = self.deferred.iter().position(|(due, _)| *due <= now) {
            return Some(Source::Deferred(i));
        }
        if !self.queue.is_empty() {
            return Some(Source::Queue);
        }
        self.discovery.running().then_some(Source::Discovery)
    }

    fn packet(&self, source: Source) -> Option<Packet> {
        match source {
            Source::Overflow => self.overflow.as_ref().map(|j| j.request.packet()),
            Source::Drain => self.drains.front().map(|&(uid, _)| {
                Packet::request(
                    CommandClass::Get,
                    uid,
                    pid::QUEUED_MESSAGE,
                    vec![crate::params::status::ADVISORY],
                )
            }),
            Source::Deferred(i) => self.deferred.get(i).map(|(_, j)| j.request.packet()),
            Source::Queue => self.queue.front().map(|j| j.request.packet()),
            Source::Discovery => self.discovery.next(),
        }
    }

    /// Fill the gap after one DMX frame. `now` is in seconds; the period and
    /// the frame are in microseconds.
    pub fn tick(
        &mut self,
        now: f64,
        period_us: u32,
        dmx_frame_us: u32,
        line: &mut dyn RdmLine,
    ) -> TickReport {
        self.budget.refill(now);
        let gap = self.budget.gap_us(period_us, dmx_frame_us);
        let mut report = TickReport {
            gap_us: gap,
            ..TickReport::default()
        };
        let mut remaining = gap;
        while let Some(source) = self.source(now) {
            let Some(mut packet) = self.packet(source) else {
                break;
            };
            packet.source = self.uid;
            packet.transaction = self.transaction;
            let worst = self.budget.worst_case_us(&self.timing, &packet);
            if remaining < i64::from(worst) {
                report.starved = true;
                break;
            }
            if !self.budget.spend() {
                break;
            }
            self.transaction = self.transaction.wrapping_add(1);
            let exchange = line.transact(&packet.encode());
            remaining -= i64::from(exchange.took_us);
            report.transactions += 1;
            report.used_us = report.used_us.saturating_add(exchange.took_us);
            self.budget.observe(Kind::of(&packet), exchange.took_us);
            if matches!(source, Source::Queue | Source::Discovery) {
                for (_, left) in &mut self.rested {
                    *left = left.saturating_sub(1);
                }
            }
            self.settle(source, &packet, exchange.reply.as_deref(), now);
        }
        report
    }

    fn take(&mut self, source: Source) -> Option<Job> {
        match source {
            Source::Overflow => self.overflow.take(),
            Source::Deferred(i) => (i < self.deferred.len()).then(|| self.deferred.remove(i).1),
            Source::Queue => self.queue.pop_front(),
            Source::Drain | Source::Discovery => None,
        }
    }

    fn failed(&mut self, uid: RdmUid) {
        let h = self.health.entry(uid).or_default();
        h.comms_errors += 1;
        h.consecutive += 1;
        h.absent = h.consecutive >= ABSENT_AFTER;
    }

    /// A device answered, having `fetched` messages this turn and more to
    /// give if `message_count` says so.
    fn answered(&mut self, uid: RdmUid, message_count: u8, fetched: u32) {
        let h = self.health.entry(uid).or_default();
        h.consecutive = 0;
        h.absent = false;
        let known = self.drains.iter().any(|(u, _)| *u == uid)
            || self.rested.iter().any(|(u, _)| *u == uid);
        if message_count == 0 || known {
            return;
        }
        if fetched < MAX_MESSAGES {
            self.drains.push_back((uid, fetched));
        } else {
            let share = if self.discovery.running() {
                DISCOVERY_SHARE
            } else {
                0
            };
            self.rested.push_back((uid, self.queue.len() + share));
        }
    }

    /// Read a reply as the answer to `sent`, or `None`.
    ///
    /// A queued message answers something asked earlier: its parameter,
    /// sub-device and whether it answers a GET or a SET are its own. A request
    /// to every sub-device may be answered in the name of any.
    fn answer_to(sent: &Packet, reply: &[u8]) -> Option<Packet> {
        let p = Packet::decode(reply).ok()?;
        let queued = sent.pid == pid::QUEUED_MESSAGE;
        let class_matches = p.command_class == sent.command_class.response()
            || (queued && p.command_class == CommandClass::SetResponse);
        let sub_device_matches =
            queued || sent.sub_device == ALL_SUB_DEVICES || p.sub_device == sent.sub_device;
        (p.source == sent.destination
            && p.destination == sent.source
            && p.transaction == sent.transaction
            && sub_device_matches
            && class_matches
            && (queued || p.pid == sent.pid))
            .then_some(p)
    }

    fn settle(&mut self, source: Source, sent: &Packet, reply: Option<&[u8]>, now: f64) {
        match source {
            Source::Discovery => self.discovery.answer(reply),
            Source::Drain => {
                let Some((uid, fetched)) = self.drains.pop_front() else {
                    return;
                };
                match reply.and_then(|r| Self::answer_to(sent, r)) {
                    Some(p) => {
                        self.answered(uid, p.message_count, fetched + 1);
                        let empty = p.pid == pid::STATUS_MESSAGES && p.data.is_empty();
                        if !empty {
                            self.messages.push((uid, p));
                        }
                    }
                    None => self.failed(uid),
                }
            }
            _ => {
                if let Some(job) = self.take(source) {
                    self.finish(job, sent, reply, now);
                }
            }
        }
    }

    /// Ask again after a lost reply, at once and before anything else, or give
    /// the job back to fail.
    ///
    /// A device sends a long answer piece by piece, each time it is asked, so
    /// after a lost piece it goes on with the next. That holds for a lost
    /// first piece too, which nothing yet marks as one. So whatever a GET
    /// brings after a loss is let run to its end and dropped, and the answer
    /// is then asked for from its start.
    fn again(&mut self, mut job: Job) -> Option<Job> {
        job.lost += 1;
        let absent = self.health(job.request.to).absent;
        if absent || job.lost >= MAX_TRIES || !job.request.repeatable() {
            return Some(job);
        }
        job.stale = job.request.class == CommandClass::Get;
        job.collected.clear();
        job.exchanges = 0;
        self.overflow = Some(job);
        None
    }

    fn finish(&mut self, mut job: Job, sent: &Packet, reply: Option<&[u8]>, now: f64) {
        let to = job.request.to;
        let outcome = if to.is_broadcast() {
            Outcome::Sent
        } else {
            let answer = reply.and_then(|r| Self::answer_to(sent, r));
            if answer.is_none() {
                match self.again(job) {
                    Some(back) => job = back,
                    None => return,
                }
            }
            match answer {
                None => {
                    self.failed(to);
                    if reply.is_none() {
                        Outcome::Timeout
                    } else {
                        Outcome::Corrupt
                    }
                }
                Some(p) => {
                    self.answered(to, p.message_count, 0);
                    job.exchanges += 1;
                    match p.response_type() {
                        Some(ResponseType::AckOverflow | ResponseType::AckTimer)
                            if job.exchanges >= MAX_EXCHANGES =>
                        {
                            Outcome::Corrupt
                        }
                        Some(ResponseType::Ack) if job.stale => {
                            job.stale = false;
                            job.collected.clear();
                            job.exchanges = 0;
                            self.overflow = Some(job);
                            return;
                        }
                        Some(ResponseType::Ack) => {
                            job.collected.extend(p.data);
                            Outcome::Ack(job.collected)
                        }
                        Some(ResponseType::AckOverflow) => {
                            job.collected.extend(p.data);
                            self.overflow = Some(job);
                            return;
                        }
                        Some(ResponseType::AckTimer) => {
                            let tenths = match p.data.as_slice() {
                                &[hi, lo, ..] => u16::from_be_bytes([hi, lo]),
                                _ => 0,
                            };
                            let wait = (f64::from(tenths) / 10.0).min(MAX_WAIT);
                            self.deferred.push((now + wait, job));
                            return;
                        }
                        Some(ResponseType::Nack) => {
                            Outcome::Nack(p.nack_reason().unwrap_or(NackReason::Other(u16::MAX)))
                        }
                        None => Outcome::Corrupt,
                    }
                }
            }
        };
        self.completed.push(Completed {
            request: job.request,
            outcome,
        });
    }
}
