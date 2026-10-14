// SPDX-License-Identifier: AGPL-3.0-only
//! Parameter data: what the common parameters carry, both ways.
//!
//! Every field is big-endian. Text is ASCII, up to 32 bytes, and may be padded
//! with NULs; reading stops at the first.

/// The longest text a parameter carries.
pub const TEXT_MAX: usize = 32;

/// Parameter data too short for what it should hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Short;

/// Reads fields in order.
pub struct Reader<'a> {
    b: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    /// Read `b` from the start.
    #[must_use]
    pub fn new(b: &'a [u8]) -> Self {
        Self { b, at: 0 }
    }

    fn take<const N: usize>(&mut self) -> Result<[u8; N], Short> {
        let s = self.b.get(self.at..self.at + N).ok_or(Short)?;
        self.at += N;
        <[u8; N]>::try_from(s).map_err(|_| Short)
    }

    /// One byte.
    ///
    /// # Errors
    /// [`Short`].
    pub fn u8(&mut self) -> Result<u8, Short> {
        self.take::<1>().map(|[b]| b)
    }

    /// Two bytes, unsigned.
    ///
    /// # Errors
    /// [`Short`].
    pub fn u16(&mut self) -> Result<u16, Short> {
        self.take().map(u16::from_be_bytes)
    }

    /// Two bytes, signed.
    ///
    /// # Errors
    /// [`Short`].
    pub fn i16(&mut self) -> Result<i16, Short> {
        self.take().map(i16::from_be_bytes)
    }

    /// Four bytes, unsigned.
    ///
    /// # Errors
    /// [`Short`].
    pub fn u32(&mut self) -> Result<u32, Short> {
        self.take().map(u32::from_be_bytes)
    }

    /// The rest, as text.
    pub fn text(&mut self) -> String {
        let rest = self.b.get(self.at..).unwrap_or(&[]);
        self.at = self.b.len();
        text(rest)
    }
}

/// Text from parameter data: up to 32 bytes, stopping at a NUL.
#[must_use]
pub fn text(b: &[u8]) -> String {
    let b = b.get(..TEXT_MAX).unwrap_or(b);
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(b.get(..end).unwrap_or(&[])).into_owned()
}

/// Text as parameter data: cut to 32 bytes, never inside a character.
#[must_use]
pub fn text_bytes(s: &str) -> Vec<u8> {
    let mut end = s.len().min(TEXT_MAX);
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s.as_bytes().get(..end).unwrap_or(&[]).to_vec()
}

/// A list of 16-bit values: `SUPPORTED_PARAMETERS`.
#[must_use]
pub fn u16s(b: &[u8]) -> Vec<u16> {
    b.as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_be_bytes(pair))
        .collect()
}

/// `DEVICE_INFO`: 19 bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceInfo {
    /// The RDM protocol version: 0x0100 for E1.20.
    pub protocol_version: u16,
    /// The manufacturer's model ID.
    pub model: u16,
    /// The product category.
    pub category: u16,
    /// The software version ID.
    pub software_version: u32,
    /// Slots used in the current personality.
    pub footprint: u16,
    /// The current personality, and how many there are.
    pub personality: (u8, u8),
    /// The start address, 1–512; 0xFFFF with no footprint.
    pub start_address: u16,
    /// Sub-devices.
    pub sub_device_count: u16,
    /// Sensors.
    pub sensor_count: u8,
}

impl DeviceInfo {
    /// The 19 bytes.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(19);
        b.extend_from_slice(&self.protocol_version.to_be_bytes());
        b.extend_from_slice(&self.model.to_be_bytes());
        b.extend_from_slice(&self.category.to_be_bytes());
        b.extend_from_slice(&self.software_version.to_be_bytes());
        b.extend_from_slice(&self.footprint.to_be_bytes());
        b.extend_from_slice(&[self.personality.0, self.personality.1]);
        b.extend_from_slice(&self.start_address.to_be_bytes());
        b.extend_from_slice(&self.sub_device_count.to_be_bytes());
        b.push(self.sensor_count);
        b
    }

    /// Read the 19 bytes.
    ///
    /// # Errors
    /// [`Short`].
    pub fn decode(b: &[u8]) -> Result<Self, Short> {
        let mut r = Reader::new(b);
        Ok(Self {
            protocol_version: r.u16()?,
            model: r.u16()?,
            category: r.u16()?,
            software_version: r.u32()?,
            footprint: r.u16()?,
            personality: (r.u8()?, r.u8()?),
            start_address: r.u16()?,
            sub_device_count: r.u16()?,
            sensor_count: r.u8()?,
        })
    }
}

/// `DMX_PERSONALITY_DESCRIPTION`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PersonalityDescription {
    /// Which personality, from 1.
    pub personality: u8,
    /// Its footprint in slots.
    pub footprint: u16,
    /// Its name.
    pub description: String,
}

impl PersonalityDescription {
    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![self.personality];
        b.extend_from_slice(&self.footprint.to_be_bytes());
        b.extend(text_bytes(&self.description));
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`Short`].
    pub fn decode(b: &[u8]) -> Result<Self, Short> {
        let mut r = Reader::new(b);
        Ok(Self {
            personality: r.u8()?,
            footprint: r.u16()?,
            description: r.text(),
        })
    }
}

/// One entry of `SLOT_INFO`: five bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlotInfo {
    /// The slot, from zero.
    pub offset: u16,
    /// Primary, or the kind of secondary.
    pub kind: u8,
    /// What it controls: a slot label ID.
    pub label: u16,
}

impl SlotInfo {
    /// Encode a list.
    #[must_use]
    pub fn encode_all(slots: &[Self]) -> Vec<u8> {
        slots
            .iter()
            .flat_map(|s| {
                let [o0, o1] = s.offset.to_be_bytes();
                let [l0, l1] = s.label.to_be_bytes();
                [o0, o1, s.kind, l0, l1]
            })
            .collect()
    }

    /// Decode a list; a trailing partial entry is ignored.
    #[must_use]
    pub fn decode_all(b: &[u8]) -> Vec<Self> {
        b.as_chunks::<5>()
            .0
            .iter()
            .filter_map(|c| {
                let mut r = Reader::new(c);
                Some(Self {
                    offset: r.u16().ok()?,
                    kind: r.u8().ok()?,
                    label: r.u16().ok()?,
                })
            })
            .collect()
    }
}

/// `SENSOR_DEFINITION`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SensorDefinition {
    /// Which sensor, from zero.
    pub number: u8,
    /// What it measures: see [`sensor`].
    pub kind: u8,
    /// Its unit.
    pub unit: u8,
    /// Its unit prefix: see [`prefix_exponent`].
    pub prefix: u8,
    /// The lowest and highest values it can report.
    pub range: (i16, i16),
    /// The lowest and highest values in normal operation.
    pub normal: (i16, i16),
    /// Bit 0: it records a value; bit 1: it tracks lowest and highest.
    pub recorded_support: u8,
    /// What it is.
    pub description: String,
}

impl SensorDefinition {
    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![self.number, self.kind, self.unit, self.prefix];
        for v in [self.range.0, self.range.1, self.normal.0, self.normal.1] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.push(self.recorded_support);
        b.extend(text_bytes(&self.description));
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`Short`].
    pub fn decode(b: &[u8]) -> Result<Self, Short> {
        let mut r = Reader::new(b);
        Ok(Self {
            number: r.u8()?,
            kind: r.u8()?,
            unit: r.u8()?,
            prefix: r.u8()?,
            range: (r.i16()?, r.i16()?),
            normal: (r.i16()?, r.i16()?),
            recorded_support: r.u8()?,
            description: r.text(),
        })
    }

    /// A raw reading in the sensor's unit, with its prefix applied.
    #[must_use]
    pub fn scaled(&self, raw: i16) -> f64 {
        f64::from(raw) * 10_f64.powi(prefix_exponent(self.prefix).unwrap_or(0))
    }

    /// Whether a reading is outside what the sensor says it can report.
    #[must_use]
    pub fn out_of_range(&self, raw: i16) -> bool {
        raw < self.range.0 || raw > self.range.1
    }
}

/// Sensor types from E1.20 that polling treats specially.
pub mod sensor {
    /// `SENS_TEMPERATURE`.
    pub const TEMPERATURE: u8 = 0x00;
    /// `SENS_VOLTAGE`.
    pub const VOLTAGE: u8 = 0x01;
    /// `SENS_CURRENT`.
    pub const CURRENT: u8 = 0x02;
}

/// A unit prefix as a power of ten: `PREFIX_MILLI` is -3.
#[must_use]
pub const fn prefix_exponent(prefix: u8) -> Option<i32> {
    Some(match prefix {
        0x00 => 0,
        0x01 => -1,
        0x02 => -2,
        0x03 => -3,
        0x04 => -6,
        0x05 => -9,
        0x06 => -12,
        0x07 => -15,
        0x08 => -18,
        0x09 => -21,
        0x0A => -24,
        0x11 => 1,
        0x12 => 2,
        0x13 => 3,
        0x14 => 6,
        0x15 => 9,
        0x16 => 12,
        0x17 => 15,
        0x18 => 18,
        0x19 => 21,
        0x1A => 24,
        _ => return None,
    })
}

/// `SENSOR_VALUE`: nine bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SensorValue {
    /// Which sensor.
    pub number: u8,
    /// Now.
    pub present: i16,
    /// The lowest since it was reset.
    pub lowest: i16,
    /// The highest since it was reset.
    pub highest: i16,
    /// The value `RECORD_SENSORS` last kept.
    pub recorded: i16,
}

impl SensorValue {
    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = vec![self.number];
        for v in [self.present, self.lowest, self.highest, self.recorded] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`Short`].
    pub fn decode(b: &[u8]) -> Result<Self, Short> {
        let mut r = Reader::new(b);
        Ok(Self {
            number: r.u8()?,
            present: r.i16()?,
            lowest: r.i16()?,
            highest: r.i16()?,
            recorded: r.i16()?,
        })
    }
}

/// How a manufacturer parameter's data is laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DataType {
    /// `DS_NOT_DEFINED`: bytes.
    NotDefined,
    /// `DS_BIT_FIELD`.
    BitField,
    /// `DS_ASCII`.
    Ascii,
    /// `DS_UNSIGNED_BYTE`.
    UnsignedByte,
    /// `DS_SIGNED_BYTE`.
    SignedByte,
    /// `DS_UNSIGNED_WORD`.
    UnsignedWord,
    /// `DS_SIGNED_WORD`.
    SignedWord,
    /// `DS_UNSIGNED_DWORD`.
    UnsignedDword,
    /// `DS_SIGNED_DWORD`.
    SignedDword,
    /// Anything else: bytes.
    Other(u8),
}

impl DataType {
    const KNOWN: [Self; 9] = [
        Self::NotDefined,
        Self::BitField,
        Self::Ascii,
        Self::UnsignedByte,
        Self::SignedByte,
        Self::UnsignedWord,
        Self::SignedWord,
        Self::UnsignedDword,
        Self::SignedDword,
    ];

    /// From the byte on the wire.
    #[must_use]
    pub fn from_code(code: u8) -> Self {
        Self::KNOWN
            .get(usize::from(code))
            .copied()
            .unwrap_or(Self::Other(code))
    }

    /// The byte on the wire.
    #[must_use]
    pub fn code(self) -> u8 {
        match self {
            Self::Other(c) => c,
            known => Self::KNOWN
                .iter()
                .position(|k| *k == known)
                .and_then(|i| u8::try_from(i).ok())
                .unwrap_or(u8::MAX),
        }
    }

    /// Bytes per element, for the numeric types.
    #[must_use]
    pub const fn width(self) -> Option<usize> {
        match self {
            Self::UnsignedByte | Self::SignedByte => Some(1),
            Self::UnsignedWord | Self::SignedWord => Some(2),
            Self::UnsignedDword | Self::SignedDword => Some(4),
            _ => None,
        }
    }

    /// Whether the numeric type is signed.
    #[must_use]
    pub const fn signed(self) -> bool {
        matches!(
            self,
            Self::SignedByte | Self::SignedWord | Self::SignedDword
        )
    }
}

/// A parameter value, presented by its description rather than by knowing it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamValue {
    /// Text.
    Text(String),
    /// A number, in the description's unit and prefix.
    Number(i64),
    /// Anything else.
    Bytes(Vec<u8>),
}

/// `PARAMETER_DESCRIPTION`: how to present a manufacturer's parameter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParameterDescription {
    /// The parameter.
    pub pid: u16,
    /// The size of its data.
    pub pdl_size: u8,
    /// Its data type.
    pub data_type: DataType,
    /// 1 get, 2 set, 3 both.
    pub command_class: u8,
    /// Its unit.
    pub unit: u8,
    /// Its unit prefix.
    pub prefix: u8,
    /// The lowest valid value, as the type reads it.
    pub min: u32,
    /// The highest valid value.
    pub max: u32,
    /// The default value.
    pub default: u32,
    /// Its name.
    pub description: String,
}

impl ParameterDescription {
    /// Whether it can be read.
    #[must_use]
    pub const fn gettable(&self) -> bool {
        self.command_class & 1 != 0
    }

    /// Whether it can be written.
    #[must_use]
    pub const fn settable(&self) -> bool {
        self.command_class & 2 != 0
    }

    /// Encode.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut b = self.pid.to_be_bytes().to_vec();
        // The fifth byte is the obsolete "type" field, sent as zero.
        b.extend_from_slice(&[self.pdl_size, self.data_type.code(), self.command_class, 0]);
        b.extend_from_slice(&[self.unit, self.prefix]);
        for v in [self.min, self.max, self.default] {
            b.extend_from_slice(&v.to_be_bytes());
        }
        b.extend(text_bytes(&self.description));
        b
    }

    /// Decode.
    ///
    /// # Errors
    /// [`Short`].
    pub fn decode(b: &[u8]) -> Result<Self, Short> {
        let mut r = Reader::new(b);
        let pid = r.u16()?;
        let pdl_size = r.u8()?;
        let data_type = DataType::from_code(r.u8()?);
        let command_class = r.u8()?;
        let _obsolete = r.u8()?;
        Ok(Self {
            pid,
            pdl_size,
            data_type,
            command_class,
            unit: r.u8()?,
            prefix: r.u8()?,
            min: r.u32()?,
            max: r.u32()?,
            default: r.u32()?,
            description: r.text(),
        })
    }

    /// A limit or default as the data type reads it: a signed type's limits
    /// are sign-extended from its width.
    #[must_use]
    pub fn limit(&self, raw: u32) -> i64 {
        let bits = self.data_type.width().map_or(32, |w| 8 * w);
        let shift = 64 - u32::try_from(bits).unwrap_or(32);
        if self.data_type.signed() {
            (i64::from(raw) << shift) >> shift
        } else {
            i64::from(raw)
        }
    }

    /// Present data the device sent for this parameter.
    #[must_use]
    pub fn present(&self, data: &[u8]) -> ParamValue {
        if self.data_type == DataType::Ascii {
            return ParamValue::Text(text(data));
        }
        match (self.data_type.width(), data) {
            (Some(1), &[b]) => ParamValue::Number(if self.data_type.signed() {
                i64::from(i8::from_be_bytes([b]))
            } else {
                i64::from(b)
            }),
            (Some(2), &[b0, b1]) => ParamValue::Number(if self.data_type.signed() {
                i64::from(i16::from_be_bytes([b0, b1]))
            } else {
                i64::from(u16::from_be_bytes([b0, b1]))
            }),
            (Some(4), &[b0, b1, b2, b3]) => ParamValue::Number(if self.data_type.signed() {
                i64::from(i32::from_be_bytes([b0, b1, b2, b3]))
            } else {
                i64::from(u32::from_be_bytes([b0, b1, b2, b3]))
            }),
            _ => ParamValue::Bytes(data.to_vec()),
        }
    }

    /// Whether a number is inside the description's limits.
    #[must_use]
    pub fn in_range(&self, v: i64) -> bool {
        self.limit(self.min) <= v && v <= self.limit(self.max)
    }
}

/// One status message: nine bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StatusMessage {
    /// The sub-device it concerns.
    pub sub_device: u16,
    /// Advisory, warning or error: see [`status`].
    pub kind: u8,
    /// What happened: a status message ID.
    pub id: u16,
    /// Its first value.
    pub data1: i16,
    /// Its second value.
    pub data2: i16,
}

impl StatusMessage {
    /// Encode a list.
    #[must_use]
    pub fn encode_all(messages: &[Self]) -> Vec<u8> {
        let mut b = Vec::with_capacity(9 * messages.len());
        for m in messages {
            b.extend_from_slice(&m.sub_device.to_be_bytes());
            b.push(m.kind);
            b.extend_from_slice(&m.id.to_be_bytes());
            b.extend_from_slice(&m.data1.to_be_bytes());
            b.extend_from_slice(&m.data2.to_be_bytes());
        }
        b
    }

    /// Decode a list; a trailing partial entry is ignored.
    #[must_use]
    pub fn decode_all(b: &[u8]) -> Vec<Self> {
        b.as_chunks::<9>()
            .0
            .iter()
            .filter_map(|c| {
                let mut r = Reader::new(c);
                Some(Self {
                    sub_device: r.u16().ok()?,
                    kind: r.u8().ok()?,
                    id: r.u16().ok()?,
                    data1: r.i16().ok()?,
                    data2: r.i16().ok()?,
                })
            })
            .collect()
    }
}

/// Status types.
pub mod status {
    /// `STATUS_NONE`.
    pub const NONE: u8 = 0x00;
    /// `STATUS_GET_LAST_MESSAGE`: the last messages again.
    pub const GET_LAST_MESSAGE: u8 = 0x01;
    /// `STATUS_ADVISORY`.
    pub const ADVISORY: u8 = 0x02;
    /// `STATUS_WARNING`.
    pub const WARNING: u8 = 0x03;
    /// `STATUS_ERROR`.
    pub const ERROR: u8 = 0x04;
}
