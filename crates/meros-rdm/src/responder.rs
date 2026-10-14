// SPDX-License-Identifier: AGPL-3.0-only
//! A responder: the device side of E1.20, in software.
//!
//! It answers every parameter in 19 §2.3's E1.20 rows, keeps queued messages,
//! sub-devices and manufacturer parameters, and splits long answers with
//! `ACK_OVERFLOW`. It can also misbehave the ways real devices do: refuse to
//! mute, answer `ACK_TIMER`, vanish. [`SimLine`] puts many on one line, and is
//! what the controller is tested against when there is no rig to hand.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::budget::{Kind, RdmTiming};
use crate::controller::{Exchange, RdmLine};
use crate::discovery::{MuteResponse, branch_range, control, encode_response};
use crate::packet::{
    ALL_SUB_DEVICES, CommandClass, MAX_PDL, NackReason, Packet, ROOT, ResponseType,
};
use crate::params::{
    DeviceInfo, ParameterDescription, PersonalityDescription, Reader, SensorDefinition,
    SensorValue, SlotInfo, StatusMessage, status, text, text_bytes,
};
use crate::pid;
use crate::uid::RdmUid;

/// A DMX personality.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Personality {
    /// Slots it uses.
    pub footprint: u16,
    /// Its name.
    pub description: String,
}

/// A sensor and its readings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sensor {
    /// What it is.
    pub definition: SensorDefinition,
    /// What it reads.
    pub value: SensorValue,
}

/// A sub-device: a dimmer channel in a rack, a cell in a multi-cell fixture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SubDevice {
    /// Its device information.
    pub info: DeviceInfo,
    /// Its label.
    pub label: String,
    /// Identifying.
    pub identify: bool,
}

type Answer = Result<Vec<u8>, NackReason>;

impl SubDevice {
    fn get(&self, pid: u16) -> Answer {
        match pid {
            pid::DEVICE_INFO => Ok(self.info.encode()),
            pid::DEVICE_LABEL => Ok(text_bytes(&self.label)),
            pid::DMX_START_ADDRESS => Ok(self.info.start_address.to_be_bytes().to_vec()),
            pid::IDENTIFY_DEVICE => Ok(vec![u8::from(self.identify)]),
            _ => Err(NackReason::UnknownPid),
        }
    }

    fn set(&mut self, pid: u16, data: &[u8]) -> Answer {
        let mut r = Reader::new(data);
        match pid {
            pid::DEVICE_LABEL => self.label = text(data),
            pid::DMX_START_ADDRESS => {
                let a = r.u16().map_err(|_| NackReason::FormatError)?;
                if !(1..=512).contains(&a) {
                    return Err(NackReason::DataOutOfRange);
                }
                self.info.start_address = a;
            }
            pid::IDENTIFY_DEVICE => self.identify = boolean(data)?,
            _ => return Err(NackReason::UnknownPid),
        }
        Ok(Vec::new())
    }
}

fn boolean(data: &[u8]) -> Result<bool, NackReason> {
    match data {
        [0] => Ok(false),
        [1] => Ok(true),
        [_] => Err(NackReason::DataOutOfRange),
        _ => Err(NackReason::FormatError),
    }
}

/// A simulated RDM responder.
#[derive(Clone, Debug)]
pub struct Responder {
    /// Its UID.
    pub uid: RdmUid,
    /// Its model ID.
    pub model_id: u16,
    /// Its product category.
    pub category: u16,
    /// Its software version ID.
    pub software_id: u32,
    /// `DEVICE_MODEL_DESCRIPTION`.
    pub model: String,
    /// `MANUFACTURER_LABEL`.
    pub manufacturer: String,
    /// `DEVICE_LABEL`.
    pub label: String,
    /// `SOFTWARE_VERSION_LABEL`.
    pub software: String,
    /// `BOOT_SOFTWARE_VERSION_ID`.
    pub boot_version: u32,
    /// Its personalities; the first is number 1.
    pub personalities: Vec<Personality>,
    /// The current personality, from 1.
    pub personality: u8,
    /// Its start address.
    pub start_address: u16,
    /// `SLOT_INFO`.
    pub slots: Vec<SlotInfo>,
    /// `SLOT_DESCRIPTION`, by slot.
    pub slot_names: BTreeMap<u16, String>,
    /// `DEFAULT_SLOT_VALUE`, by slot.
    pub slot_defaults: BTreeMap<u16, u8>,
    /// Its sensors, by number.
    pub sensors: Vec<Sensor>,
    /// Simple parameters, read and written as they are: hours, lamp state,
    /// display, pan and tilt inversion.
    pub values: BTreeMap<u16, Vec<u8>>,
    /// Manufacturer parameters: how to present each, and its value.
    pub manufacturer_pids: BTreeMap<u16, (ParameterDescription, Vec<u8>)>,
    /// Status messages not yet collected.
    pub status: Vec<StatusMessage>,
    /// `STATUS_ID_DESCRIPTION`, by ID.
    pub status_descriptions: BTreeMap<u16, String>,
    /// `SELF_TEST_DESCRIPTION`, by test.
    pub self_tests: BTreeMap<u8, String>,
    /// Queued messages: a parameter and its data.
    pub queued: VecDeque<(u16, Vec<u8>)>,
    /// Sub-devices, from 1.
    pub sub_devices: BTreeMap<u16, SubDevice>,
    /// Muted by discovery.
    pub muted: bool,
    /// Obeys `DISC_MUTE`. A device that does not answers every branch.
    pub mutes: bool,
    /// On the line. An absent responder answers nothing.
    pub present: bool,
    /// Answer this many more GETs with `ACK_TIMER`.
    pub ack_timers: u8,
    /// `RESET_DEVICE` requests received.
    pub resets: u32,
    last_status: Vec<StatusMessage>,
    overflow: Option<(u16, Vec<u8>)>,
}

impl Responder {
    /// A responder with two personalities of 8 and 16 slots, at address 1.
    #[must_use]
    pub fn new(uid: RdmUid, model: &str) -> Self {
        let values = [
            (pid::IDENTIFY_DEVICE, vec![0]),
            (pid::DEVICE_HOURS, vec![0; 4]),
            (pid::LAMP_HOURS, vec![0; 4]),
            (pid::LAMP_STRIKES, vec![0; 4]),
            (pid::LAMP_STATE, vec![1]),
            (pid::LAMP_ON_MODE, vec![0]),
            (pid::DEVICE_POWER_CYCLES, vec![0; 4]),
            (pid::DISPLAY_INVERT, vec![0]),
            (pid::DISPLAY_LEVEL, vec![255]),
            (pid::PAN_INVERT, vec![0]),
            (pid::TILT_INVERT, vec![0]),
            (pid::PAN_TILT_SWAP, vec![0]),
            (pid::PERFORM_SELFTEST, vec![0]),
            (pid::FACTORY_DEFAULTS, vec![1]),
            (
                pid::SUB_DEVICE_STATUS_REPORT_THRESHOLD,
                vec![status::ADVISORY],
            ),
        ];
        Self {
            uid,
            model_id: 1,
            category: 0x0101,
            software_id: 1,
            model: model.to_owned(),
            manufacturer: "Lights".to_owned(),
            label: String::new(),
            software: "1.0".to_owned(),
            boot_version: 1,
            personalities: vec![
                Personality {
                    footprint: 8,
                    description: "Standard".to_owned(),
                },
                Personality {
                    footprint: 16,
                    description: "Extended".to_owned(),
                },
            ],
            personality: 1,
            start_address: 1,
            slots: (0..8)
                .map(|offset| SlotInfo {
                    offset,
                    kind: 0,
                    label: 1,
                })
                .collect(),
            slot_names: BTreeMap::new(),
            slot_defaults: BTreeMap::new(),
            sensors: Vec::new(),
            values: values.into_iter().collect(),
            manufacturer_pids: BTreeMap::new(),
            status: Vec::new(),
            status_descriptions: BTreeMap::new(),
            self_tests: BTreeMap::from([(1, "Pan and tilt".to_owned())]),
            queued: VecDeque::new(),
            sub_devices: BTreeMap::new(),
            muted: false,
            mutes: true,
            present: true,
            ack_timers: 0,
            resets: 0,
            last_status: Vec::new(),
            overflow: None,
        }
    }

    /// `DEVICE_INFO` as it stands.
    #[must_use]
    pub fn device_info(&self) -> DeviceInfo {
        let footprint = self
            .personalities
            .get(usize::from(self.personality).wrapping_sub(1))
            .map_or(0, |p| p.footprint);
        DeviceInfo {
            protocol_version: 0x0100,
            model: self.model_id,
            category: self.category,
            software_version: self.software_id,
            footprint,
            personality: (
                self.personality,
                u8::try_from(self.personalities.len()).unwrap_or(u8::MAX),
            ),
            start_address: if footprint == 0 {
                0xFFFF
            } else {
                self.start_address
            },
            sub_device_count: u16::try_from(self.sub_devices.len()).unwrap_or(u16::MAX),
            sensor_count: u8::try_from(self.sensors.len()).unwrap_or(u8::MAX),
        }
    }

    /// Answer a request as the device would: the bytes it puts on the line,
    /// or nothing. Broadcasts are acted on and never answered, except
    /// `DISC_UNIQUE_BRANCH`.
    pub fn handle(&mut self, request: &Packet) -> Option<Vec<u8>> {
        if !self.present || !request.destination.reaches(self.uid) {
            return None;
        }
        let mut reply = match request.command_class {
            CommandClass::Discovery => return self.discovery(request),
            CommandClass::Get | CommandClass::Set => self.command(request),
            _ => return None,
        };
        if request.destination.is_broadcast() {
            return None;
        }
        reply.message_count = u8::try_from(self.queued.len()).unwrap_or(u8::MAX);
        Some(reply.encode())
    }

    fn discovery(&mut self, p: &Packet) -> Option<Vec<u8>> {
        match p.pid {
            pid::DISC_UNIQUE_BRANCH => {
                let (lower, upper) = branch_range(p)?;
                let silent = self.muted && self.mutes;
                (!silent && lower <= self.uid && self.uid <= upper)
                    .then(|| encode_response(self.uid, 7))
            }
            pid::DISC_MUTE | pid::DISC_UN_MUTE => {
                self.muted = p.pid == pid::DISC_MUTE;
                if p.destination.is_broadcast() {
                    return None;
                }
                let response = MuteResponse {
                    control: if self.sub_devices.is_empty() {
                        0
                    } else {
                        control::SUB_DEVICE
                    },
                    binding: None,
                };
                Some(
                    p.reply(self.uid, ResponseType::Ack, response.encode())
                        .encode(),
                )
            }
            _ => None,
        }
    }

    fn command(&mut self, p: &Packet) -> Packet {
        let get = p.command_class == CommandClass::Get;
        if get && self.ack_timers > 0 {
            self.ack_timers -= 1;
            // Ask again in 100 ms.
            return p.reply(self.uid, ResponseType::AckTimer, vec![0, 1]);
        }
        if p.sub_device != ROOT {
            return self.sub_command(p);
        }
        if get && p.pid == pid::QUEUED_MESSAGE {
            let (pid, data) = self
                .queued
                .pop_front()
                .unwrap_or((pid::STATUS_MESSAGES, Vec::new()));
            let mut r = p.reply(self.uid, ResponseType::Ack, data);
            r.pid = pid;
            return r;
        }
        let pending = self.overflow.take();
        let answer = match pending {
            Some((pid, rest)) if get && pid == p.pid => Ok(rest),
            _ if get => self.get(p.pid, &p.data),
            _ => self.set(p.pid, &p.data),
        };
        match answer {
            Ok(mut data) if data.len() > MAX_PDL => {
                let rest = data.split_off(MAX_PDL);
                self.overflow = Some((p.pid, rest));
                p.reply(self.uid, ResponseType::AckOverflow, data)
            }
            Ok(data) => p.reply(self.uid, ResponseType::Ack, data),
            Err(reason) => p.nack(self.uid, reason),
        }
    }

    fn sub_command(&mut self, p: &Packet) -> Packet {
        let answer = match (p.command_class, p.sub_device) {
            (CommandClass::Set, ALL_SUB_DEVICES) => self
                .sub_devices
                .values_mut()
                .try_for_each(|d| d.set(p.pid, &p.data).map(drop))
                .map(|()| Vec::new()),
            (class, n) => match self.sub_devices.get_mut(&n) {
                None => Err(NackReason::SubDeviceOutOfRange),
                Some(d) if class == CommandClass::Get => d.get(p.pid),
                Some(d) => d.set(p.pid, &p.data),
            },
        };
        match answer {
            Ok(data) => p.reply(self.uid, ResponseType::Ack, data),
            Err(reason) => p.nack(self.uid, reason),
        }
    }

    fn supported(&self) -> Vec<u8> {
        let mut pids: BTreeSet<u16> = [
            pid::DEVICE_MODEL_DESCRIPTION,
            pid::MANUFACTURER_LABEL,
            pid::DEVICE_LABEL,
            pid::BOOT_SOFTWARE_VERSION_ID,
            pid::DMX_PERSONALITY,
            pid::DMX_PERSONALITY_DESCRIPTION,
            pid::SLOT_INFO,
            pid::SLOT_DESCRIPTION,
            pid::DEFAULT_SLOT_VALUE,
            pid::STATUS_MESSAGES,
            pid::STATUS_ID_DESCRIPTION,
            pid::QUEUED_MESSAGE,
            pid::SELF_TEST_DESCRIPTION,
            pid::RESET_DEVICE,
        ]
        .into_iter()
        .chain(self.values.keys().copied())
        .chain(self.manufacturer_pids.keys().copied())
        .collect();
        if !self.sensors.is_empty() {
            pids.extend([
                pid::SENSOR_DEFINITION,
                pid::SENSOR_VALUE,
                pid::RECORD_SENSORS,
            ]);
        }
        if !self.manufacturer_pids.is_empty() {
            pids.insert(pid::PARAMETER_DESCRIPTION);
        }
        pids.into_iter().flat_map(u16::to_be_bytes).collect()
    }

    fn sensor(&mut self, data: &[u8]) -> Result<&mut Sensor, NackReason> {
        let n = Reader::new(data)
            .u8()
            .map_err(|_| NackReason::FormatError)?;
        self.sensors
            .get_mut(usize::from(n))
            .ok_or(NackReason::DataOutOfRange)
    }

    /// Messages of `kind` or worse, collected: each is reported once, and
    /// `STATUS_GET_LAST_MESSAGE` repeats the last answer.
    fn status_messages(&mut self, kind: u8) -> Answer {
        Ok(match kind {
            status::NONE => Vec::new(),
            status::GET_LAST_MESSAGE => StatusMessage::encode_all(&self.last_status),
            status::ADVISORY..=status::ERROR => {
                let (out, keep) = self.status.iter().partition(|m| m.kind >= kind);
                self.status = keep;
                self.last_status = out;
                StatusMessage::encode_all(&self.last_status)
            }
            _ => return Err(NackReason::DataOutOfRange),
        })
    }

    fn get(&mut self, pid: u16, data: &[u8]) -> Answer {
        let mut r = Reader::new(data);
        let format = |_| NackReason::FormatError;
        Ok(match pid {
            pid::SUPPORTED_PARAMETERS => self.supported(),
            pid::PARAMETER_DESCRIPTION => {
                let asked = r.u16().map_err(format)?;
                let (description, _) = self
                    .manufacturer_pids
                    .get(&asked)
                    .ok_or(NackReason::DataOutOfRange)?;
                description.encode()
            }
            pid::DEVICE_INFO => self.device_info().encode(),
            pid::DEVICE_MODEL_DESCRIPTION => text_bytes(&self.model),
            pid::MANUFACTURER_LABEL => text_bytes(&self.manufacturer),
            pid::DEVICE_LABEL => text_bytes(&self.label),
            pid::SOFTWARE_VERSION_LABEL => text_bytes(&self.software),
            pid::BOOT_SOFTWARE_VERSION_ID => self.boot_version.to_be_bytes().to_vec(),
            pid::DMX_START_ADDRESS => self.device_info().start_address.to_be_bytes().to_vec(),
            pid::DMX_PERSONALITY => {
                let (current, count) = self.device_info().personality;
                vec![current, count]
            }
            pid::DMX_PERSONALITY_DESCRIPTION => {
                let n = r.u8().map_err(format)?;
                let p = self
                    .personalities
                    .get(usize::from(n).wrapping_sub(1))
                    .ok_or(NackReason::DataOutOfRange)?;
                PersonalityDescription {
                    personality: n,
                    footprint: p.footprint,
                    description: p.description.clone(),
                }
                .encode()
            }
            pid::SLOT_INFO => SlotInfo::encode_all(&self.slots),
            pid::SLOT_DESCRIPTION => {
                let slot = r.u16().map_err(format)?;
                let name = self
                    .slot_names
                    .get(&slot)
                    .ok_or(NackReason::DataOutOfRange)?;
                let mut b = slot.to_be_bytes().to_vec();
                b.extend(text_bytes(name));
                b
            }
            pid::DEFAULT_SLOT_VALUE => self
                .slot_defaults
                .iter()
                .flat_map(|(slot, v)| {
                    let [hi, lo] = slot.to_be_bytes();
                    [hi, lo, *v]
                })
                .collect(),
            pid::SENSOR_DEFINITION => self.sensor(data)?.definition.encode(),
            pid::SENSOR_VALUE => self.sensor(data)?.value.encode(),
            pid::STATUS_MESSAGES => self.status_messages(r.u8().map_err(format)?)?,
            pid::STATUS_ID_DESCRIPTION => {
                let id = r.u16().map_err(format)?;
                text_bytes(
                    self.status_descriptions
                        .get(&id)
                        .ok_or(NackReason::DataOutOfRange)?,
                )
            }
            pid::SELF_TEST_DESCRIPTION => {
                let n = r.u8().map_err(format)?;
                let name = self.self_tests.get(&n).ok_or(NackReason::DataOutOfRange)?;
                let mut b = vec![n];
                b.extend(text_bytes(name));
                b
            }
            _ => {
                if let Some((description, value)) = self.manufacturer_pids.get(&pid) {
                    if !description.gettable() {
                        return Err(NackReason::UnsupportedCommandClass);
                    }
                    return Ok(value.clone());
                }
                let set_only = matches!(pid, pid::RESET_DEVICE | pid::RECORD_SENSORS);
                return self.values.get(&pid).cloned().ok_or(if set_only {
                    NackReason::UnsupportedCommandClass
                } else {
                    NackReason::UnknownPid
                });
            }
        })
    }

    fn set(&mut self, pid: u16, data: &[u8]) -> Answer {
        let mut r = Reader::new(data);
        let format = |_| NackReason::FormatError;
        match pid {
            pid::DEVICE_LABEL => self.label = text(data),
            pid::DMX_START_ADDRESS => {
                let a = r.u16().map_err(format)?;
                if !(1..=512).contains(&a) {
                    return Err(NackReason::DataOutOfRange);
                }
                self.start_address = a;
            }
            pid::DMX_PERSONALITY => {
                let n = r.u8().map_err(format)?;
                if n == 0 || usize::from(n) > self.personalities.len() {
                    return Err(NackReason::DataOutOfRange);
                }
                self.personality = n;
            }
            pid::SENSOR_VALUE | pid::RECORD_SENSORS => {
                let n = r.u8().map_err(format)?;
                let record = pid == pid::RECORD_SENSORS;
                let reset = |s: &mut Sensor| {
                    let v = &mut s.value;
                    if record {
                        v.recorded = v.present;
                    } else {
                        (v.lowest, v.highest, v.recorded) = (v.present, v.present, v.present);
                    }
                };
                if n == 0xFF {
                    self.sensors.iter_mut().for_each(reset);
                    return Ok(if record {
                        Vec::new()
                    } else {
                        SensorValue {
                            number: 0xFF,
                            ..SensorValue::default()
                        }
                        .encode()
                    });
                }
                let s = self.sensor(data)?;
                reset(s);
                return Ok(if record { Vec::new() } else { s.value.encode() });
            }
            pid::RESET_DEVICE => match data {
                [0x01 | 0xFF] => self.resets += 1,
                [_] => return Err(NackReason::DataOutOfRange),
                _ => return Err(NackReason::FormatError),
            },
            pid::IDENTIFY_DEVICE => {
                self.values.insert(pid, vec![u8::from(boolean(data)?)]);
            }
            _ => {
                if let Some((description, value)) = self.manufacturer_pids.get_mut(&pid) {
                    if !description.settable() {
                        return Err(NackReason::UnsupportedCommandClass);
                    }
                    if data.len() != usize::from(description.pdl_size) {
                        return Err(NackReason::FormatError);
                    }
                    *value = data.to_vec();
                } else if let Some(value) = self.values.get_mut(&pid) {
                    if data.len() != value.len() {
                        return Err(NackReason::FormatError);
                    }
                    *value = data.to_vec();
                } else if pid::name(pid).is_some() {
                    return Err(NackReason::UnsupportedCommandClass);
                } else {
                    return Err(NackReason::UnknownPid);
                }
            }
        }
        Ok(Vec::new())
    }
}

/// Many responders on one line.
///
/// A collision is modelled two ways. Discovery answers have no break and are
/// designed to overlap: they are `AND`ed, and almost always fail to decode.
/// Ordinary responses start with a break, so two never line up bit for bit:
/// they arrive garbled, even when their bytes are identical — which is how
/// two devices sharing a UID are caught.
#[derive(Clone, Debug, Default)]
pub struct SimLine {
    /// The responders on the line.
    pub responders: Vec<Responder>,
    /// Answers to give to the next branches instead of the real ones: for
    /// testing what a collision that happens to decode does.
    pub forged: VecDeque<Vec<u8>>,
    /// Requests sent.
    pub requests: u64,
    /// Line timings, for how long each exchange takes.
    pub timing: RdmTiming,
}

impl SimLine {
    /// A line of responders.
    #[must_use]
    pub fn new(responders: Vec<Responder>) -> Self {
        Self {
            responders,
            ..Self::default()
        }
    }

    /// Send a request; get what comes back.
    pub fn send(&mut self, request: &[u8]) -> Option<Vec<u8>> {
        self.requests += 1;
        let p = Packet::decode(request).ok()?;
        let replies: Vec<Vec<u8>> = self
            .responders
            .iter_mut()
            .filter_map(|r| r.handle(&p))
            .collect();
        let branch = p.pid == pid::DISC_UNIQUE_BRANCH;
        if branch && let Some(forged) = self.forged.pop_front() {
            return Some(forged);
        }
        let mut line = collide(&replies)?;
        if !branch
            && replies.len() > 1
            && let Some(last) = line.last_mut()
        {
            *last ^= 0xFF;
        }
        Some(line)
    }

    /// A responder, by UID.
    pub fn responder(&mut self, uid: RdmUid) -> Option<&mut Responder> {
        self.responders.iter_mut().find(|r| r.uid == uid)
    }
}

impl RdmLine for SimLine {
    fn transact(&mut self, request: &[u8]) -> Exchange {
        let t = self.timing;
        let sent = t.packet_us(request.len());
        let kind = Packet::decode(request).map_or(Kind::Command, |p| Kind::of(&p));
        let reply = self.send(request);
        let wait = match (&reply, kind) {
            (_, Kind::Branch) => t.discovery_window_us,
            (_, Kind::Broadcast) => 0,
            (Some(r), Kind::Command) => t.inter_packet_us + t.packet_us(r.len()),
            (None, Kind::Command) => t.response_timeout_us,
        };
        Exchange {
            reply,
            took_us: sent + wait + t.inter_packet_us,
        }
    }
}

/// What the line carries when several answer at once: the bytes `AND`ed.
#[must_use]
pub fn collide(replies: &[Vec<u8>]) -> Option<Vec<u8>> {
    let (first, rest) = replies.split_first()?;
    Some(rest.iter().fold(first.clone(), |acc, r| {
        acc.iter().zip(r).map(|(a, b)| a & b).collect()
    }))
}
