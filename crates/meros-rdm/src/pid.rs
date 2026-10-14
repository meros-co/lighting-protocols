// SPDX-License-Identifier: AGPL-3.0-only
//! Parameter IDs from E1.20, and the range manufacturers define their own in.
//!
//! E1.37-1, -2 and -7 add dimmer, network and gateway parameters. Those are
//! not listed here yet: they are to be taken from the standards themselves,
//! not from memory. Until then a device's E1.37 parameters still work, as
//! unknown parameters passed through as bytes.

macro_rules! pids {
    ($($name:ident = $value:literal,)*) => {
        $(
            #[doc = concat!("`", stringify!($name), "`.")]
            pub const $name: u16 = $value;
        )*

        /// Every parameter this knows, by name.
        pub const ALL: &[(u16, &str)] = &[$(($value, stringify!($name)),)*];
    };
}

pids! {
    DISC_UNIQUE_BRANCH = 0x0001,
    DISC_MUTE = 0x0002,
    DISC_UN_MUTE = 0x0003,
    PROXIED_DEVICES = 0x0010,
    PROXIED_DEVICE_COUNT = 0x0011,
    COMMS_STATUS = 0x0015,
    QUEUED_MESSAGE = 0x0020,
    STATUS_MESSAGES = 0x0030,
    STATUS_ID_DESCRIPTION = 0x0031,
    CLEAR_STATUS_ID = 0x0032,
    SUB_DEVICE_STATUS_REPORT_THRESHOLD = 0x0033,
    SUPPORTED_PARAMETERS = 0x0050,
    PARAMETER_DESCRIPTION = 0x0051,
    DEVICE_INFO = 0x0060,
    PRODUCT_DETAIL_ID_LIST = 0x0070,
    DEVICE_MODEL_DESCRIPTION = 0x0080,
    MANUFACTURER_LABEL = 0x0081,
    DEVICE_LABEL = 0x0082,
    FACTORY_DEFAULTS = 0x0090,
    LANGUAGE_CAPABILITIES = 0x00A0,
    LANGUAGE = 0x00B0,
    SOFTWARE_VERSION_LABEL = 0x00C0,
    BOOT_SOFTWARE_VERSION_ID = 0x00C1,
    BOOT_SOFTWARE_VERSION_LABEL = 0x00C2,
    DMX_PERSONALITY = 0x00E0,
    DMX_PERSONALITY_DESCRIPTION = 0x00E1,
    DMX_START_ADDRESS = 0x00F0,
    SLOT_INFO = 0x0120,
    SLOT_DESCRIPTION = 0x0121,
    DEFAULT_SLOT_VALUE = 0x0122,
    SENSOR_DEFINITION = 0x0200,
    SENSOR_VALUE = 0x0201,
    RECORD_SENSORS = 0x0202,
    DEVICE_HOURS = 0x0400,
    LAMP_HOURS = 0x0401,
    LAMP_STRIKES = 0x0402,
    LAMP_STATE = 0x0403,
    LAMP_ON_MODE = 0x0404,
    DEVICE_POWER_CYCLES = 0x0405,
    DISPLAY_INVERT = 0x0500,
    DISPLAY_LEVEL = 0x0501,
    PAN_INVERT = 0x0600,
    TILT_INVERT = 0x0601,
    PAN_TILT_SWAP = 0x0602,
    REAL_TIME_CLOCK = 0x0603,
    IDENTIFY_DEVICE = 0x1000,
    RESET_DEVICE = 0x1001,
    POWER_STATE = 0x1010,
    PERFORM_SELFTEST = 0x1020,
    SELF_TEST_DESCRIPTION = 0x1021,
    CAPTURE_PRESET = 0x1030,
    PRESET_PLAYBACK = 0x1031,
}

/// The parameters a controller supports, from E1.20.
pub const REQUIRED: &[u16] = &[
    DEVICE_INFO,
    DEVICE_MODEL_DESCRIPTION,
    MANUFACTURER_LABEL,
    DEVICE_LABEL,
    SOFTWARE_VERSION_LABEL,
    BOOT_SOFTWARE_VERSION_ID,
    DISC_UNIQUE_BRANCH,
    DISC_MUTE,
    DISC_UN_MUTE,
    SUPPORTED_PARAMETERS,
    PARAMETER_DESCRIPTION,
    DMX_START_ADDRESS,
    DMX_PERSONALITY,
    DMX_PERSONALITY_DESCRIPTION,
    SLOT_INFO,
    SLOT_DESCRIPTION,
    DEFAULT_SLOT_VALUE,
    SENSOR_DEFINITION,
    SENSOR_VALUE,
    RECORD_SENSORS,
    DEVICE_HOURS,
    LAMP_HOURS,
    LAMP_STRIKES,
    LAMP_STATE,
    LAMP_ON_MODE,
    DEVICE_POWER_CYCLES,
    IDENTIFY_DEVICE,
    RESET_DEVICE,
    FACTORY_DEFAULTS,
    PERFORM_SELFTEST,
    SELF_TEST_DESCRIPTION,
    DISPLAY_INVERT,
    DISPLAY_LEVEL,
    PAN_INVERT,
    TILT_INVERT,
    PAN_TILT_SWAP,
    STATUS_MESSAGES,
    STATUS_ID_DESCRIPTION,
    SUB_DEVICE_STATUS_REPORT_THRESHOLD,
    QUEUED_MESSAGE,
];

/// A parameter's name, if this knows it.
#[must_use]
pub fn name(pid: u16) -> Option<&'static str> {
    ALL.iter().find(|(p, _)| *p == pid).map(|(_, n)| *n)
}

/// Whether a manufacturer defined this parameter: 0x8000 to 0xFFDF. Its
/// meaning comes from the device, through `PARAMETER_DESCRIPTION`.
#[must_use]
pub const fn is_manufacturer(pid: u16) -> bool {
    pid >= 0x8000 && pid <= 0xFFDF
}
