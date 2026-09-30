// SPDX-License-Identifier: Apache-2.0
//! E1.20 on the wire: the message, the discovery encoding, parameter data, and
//! the simulated responder the controller is tested against.

#![allow(clippy::unwrap_used, clippy::indexing_slicing, clippy::too_many_lines)]

use meros_rdm::discovery::{
    DiscoveryError, MuteResponse, branch, control, decode_response, encode_response, mute,
};
use meros_rdm::packet::{ALL_SUB_DEVICES, checksum};
use meros_rdm::params::{
    DataType, DeviceInfo, ParamValue, ParameterDescription, SensorDefinition, SensorValue,
    StatusMessage, status, text, text_bytes, u16s,
};
use meros_rdm::responder::{Sensor, SubDevice, collide};
use meros_rdm::{
    CommandClass, NackReason, Packet, RdmError, RdmUid, Responder, ResponseType, SimLine, pid,
};

const CONTROLLER: RdmUid = RdmUid::new(0x7FF0, 1);

/// A `GET_COMMAND` for `DEVICE_INFO`, byte by byte against E1.20's layout.
#[test]
fn a_request_matches_the_standard_layout() {
    let p = Packet {
        source: CONTROLLER,
        transaction: 5,
        ..Packet::request(
            CommandClass::Get,
            RdmUid::new(0x4150, 0x0102_0304),
            pid::DEVICE_INFO,
            vec![],
        )
    };
    let b = p.encode();
    assert_eq!(b.len(), 26);
    assert_eq!(
        &b[..3],
        &[0xCC, 0x01, 24],
        "start code, sub-start code, length"
    );
    assert_eq!(
        &b[3..9],
        &[0x41, 0x50, 1, 2, 3, 4],
        "destination, most significant first"
    );
    assert_eq!(&b[9..15], &[0x7F, 0xF0, 0, 0, 0, 1], "source");
    assert_eq!(
        &b[15..20],
        &[5, 1, 0, 0, 0],
        "transaction, port 1, count, root"
    );
    assert_eq!(
        &b[20..24],
        &[0x20, 0x00, 0x60, 0],
        "GET, DEVICE_INFO, no data"
    );
    let sum: u32 = b[..24].iter().map(|&x| u32::from(x)).sum();
    assert_eq!(&b[24..], &u16::try_from(sum).unwrap().to_be_bytes());
    assert_eq!(Packet::decode(&b).unwrap(), p);
    assert_eq!(p.response_type(), None, "a request is not an answer");
    assert_eq!(p.nack_reason(), None);

    // Data is carried and counted in the length; more than 231 bytes is cut.
    let long = Packet::request(CommandClass::Set, RdmUid::ALL, 0x8001, vec![7; 300]).encode();
    assert_eq!((long[2], long[23], long.len()), (255, 231, 257));
    assert_eq!(Packet::decode(&long).unwrap().data.len(), 231);
}

#[test]
fn a_damaged_message_is_refused() {
    let good = Packet::request(
        CommandClass::Get,
        RdmUid::new(1, 2),
        pid::DEVICE_LABEL,
        vec![],
    )
    .encode();
    let mut flipped = good.clone();
    flipped[10] ^= 0x04;
    assert!(matches!(
        Packet::decode(&flipped),
        Err(RdmError::Checksum { .. })
    ));
    let mut other = good.clone();
    other[0] = 0x00;
    assert_eq!(Packet::decode(&other), Err(RdmError::NotRdm));
    let mut sub = good.clone();
    sub[1] = 0x02;
    assert_eq!(Packet::decode(&sub), Err(RdmError::NotRdm));
    assert_eq!(Packet::decode(&good[..25]), Err(RdmError::Short));
    assert_eq!(Packet::decode(&good[..2]), Err(RdmError::Short));
    // A length below the header, and a length the data length disagrees with,
    // each with a checksum that matches: the header is still not believed.
    let reseal = |mut b: Vec<u8>| {
        let n = usize::from(b[2]);
        b.truncate(n);
        let sum = checksum(&b);
        b.extend_from_slice(&sum.to_be_bytes());
        b
    };
    let mut tiny = good.clone();
    tiny[2] = 23;
    assert_eq!(Packet::decode(&tiny), Err(RdmError::Length(23)));
    let mut pdl = good.clone();
    pdl[23] = 1;
    assert_eq!(Packet::decode(&reseal(pdl)), Err(RdmError::Length(24)));
    let mut class = good;
    class[20] = 0x40;
    assert_eq!(
        Packet::decode(&reseal(class)),
        Err(RdmError::CommandClass(0x40))
    );
}

#[test]
fn uids_and_command_classes() {
    let uid = RdmUid::new(0x4150, 0x0000_00FF);
    assert_eq!(uid.to_string(), "4150:000000FF");
    assert_eq!(RdmUid::from_u64(uid.to_u64()), uid);
    assert_eq!(RdmUid::from_u64(0xFFFF_0000_0000_0001), RdmUid::new(0, 1));
    assert!(RdmUid::ALL.reaches(uid) && RdmUid::all_of(0x4150).reaches(uid));
    assert!(!RdmUid::all_of(0x4151).reaches(uid) && !RdmUid::new(0x4150, 1).reaches(uid));
    assert!(RdmUid::all_of(0x4150).is_broadcast() && !uid.is_broadcast());
    assert!(
        RdmUid::new(1, 0) > RdmUid::new(0, 0xFFFF_FFFF),
        "manufacturer first"
    );
    for class in [
        CommandClass::Discovery,
        CommandClass::Get,
        CommandClass::Set,
    ] {
        assert!(!class.is_response() && class.response().is_response());
        assert_eq!(
            CommandClass::from_code(class.response().code()),
            Some(class.response())
        );
        assert_eq!(class.response().response(), class.response());
    }
    assert_eq!(CommandClass::from_code(0x22), None);
    for (code, reason) in [
        (0, NackReason::UnknownPid),
        (6, NackReason::DataOutOfRange),
        (10, NackReason::ProxyBufferFull),
    ] {
        assert_eq!((NackReason::from_code(code), reason.code()), (reason, code));
    }
    assert_eq!(NackReason::from_code(0x8000), NackReason::Other(0x8000));
    assert_eq!(NackReason::Other(0x8000).code(), 0x8000);
    assert_eq!(ResponseType::from_code(4), None);
}

/// E1.20's encoding, worked by hand for 1234:56789ABC.
#[test]
fn the_discovery_answer_is_encoded_as_the_standard_says() {
    let uid = RdmUid::new(0x1234, 0x5678_9ABC);
    let b = encode_response(uid, 7);
    assert_eq!(
        b,
        vec![
            0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xFE, 0xAA, //
            0xBA, 0x57, 0xBE, 0x75, 0xFE, 0x57, 0xFA, 0x7D, 0xBA, 0xDF, 0xBE, 0xFD, //
            0xAA, 0x5D, 0xEE, 0x75,
        ]
    );
    assert_eq!(decode_response(&b), Ok(uid));
    // A responder may shorten its preamble, down to none.
    assert_eq!(decode_response(&encode_response(uid, 0)), Ok(uid));
    assert_eq!(encode_response(uid, 20).len(), 24, "never more than seven");
    let mut long = vec![0xFE];
    long.extend(&b);
    assert_eq!(decode_response(&long), Err(DiscoveryError::Preamble));
    assert_eq!(decode_response(&b[8..]), Err(DiscoveryError::NoSeparator));
    assert_eq!(decode_response(&b[..23]), Err(DiscoveryError::Short));
    let mut bad_pair = b.clone();
    bad_pair[8] = 0x12;
    assert_eq!(decode_response(&bad_pair), Err(DiscoveryError::Encoding));
    let mut bad_pair2 = b.clone();
    bad_pair2[9] = 0x02;
    assert_eq!(decode_response(&bad_pair2), Err(DiscoveryError::Encoding));
    let mut bad_sum = b.clone();
    bad_sum[23] = 0x77;
    assert_eq!(decode_response(&bad_sum), Err(DiscoveryError::Checksum));

    // Two devices at once: the line carries both, and the result is refused.
    let far = encode_response(RdmUid::new(0x4321, 0x0000_0001), 7);
    assert!(decode_response(&collide(&[b.clone(), far]).unwrap()).is_err());
    // But not always: …9ABC and …9ABD collide into a clean …9ABC. That one is
    // real, so no harm; a clean decode naming a device outside the branch is
    // what the range check is for.
    let near = encode_response(RdmUid::new(0x1234, 0x5678_9ABD), 7);
    assert_eq!(decode_response(&collide(&[b, near]).unwrap()), Ok(uid));
    assert_eq!(collide(&[]), None);
}

#[test]
fn responders_answer_discovery() {
    let a = RdmUid::new(0x4150, 10);
    let b = RdmUid::new(0x4150, 20);
    let mut line = SimLine::new(vec![Responder::new(a, "A"), Responder::new(b, "B")]);
    let ask = |line: &mut SimLine, lo, hi| {
        line.transact(&branch(RdmUid::new(0x4150, lo), RdmUid::new(0x4150, hi)).encode())
    };
    assert!(ask(&mut line, 0, 5).is_none(), "nobody in the branch");
    assert_eq!(decode_response(&ask(&mut line, 0, 15).unwrap()), Ok(a));
    assert_eq!(
        decode_response(&ask(&mut line, 15, 30).unwrap()),
        Ok(b),
        "a device below the branch is quiet"
    );
    assert!(
        decode_response(&ask(&mut line, 0, 30).unwrap()).is_err(),
        "both answer"
    );

    // Muted, it stays quiet; the answer to a mute says what it is.
    let answer = Packet::decode(&line.transact(&mute(a, true).encode()).unwrap()).unwrap();
    assert_eq!(
        (answer.command_class, answer.pid, answer.source),
        (CommandClass::DiscoveryResponse, pid::DISC_MUTE, a)
    );
    assert_eq!(
        MuteResponse::decode(&answer.data),
        MuteResponse {
            control: 0,
            binding: None
        }
    );
    assert_eq!(decode_response(&ask(&mut line, 0, 30).unwrap()), Ok(b));
    // A broadcast un-mute is obeyed and not answered.
    assert!(line.transact(&mute(RdmUid::ALL, false).encode()).is_none());
    assert!(decode_response(&ask(&mut line, 0, 30).unwrap()).is_err());
    // A device that ignores mutes keeps answering.
    line.responder(a).unwrap().mutes = false;
    line.transact(&mute(RdmUid::ALL, true).encode());
    assert_eq!(decode_response(&ask(&mut line, 0, 30).unwrap()), Ok(a));
    // A device with sub-devices says so; a binding UID travels with it.
    let r = line.responder(b).unwrap();
    r.sub_devices.insert(
        1,
        SubDevice {
            info: DeviceInfo::default(),
            label: String::new(),
            identify: false,
        },
    );
    let answer = Packet::decode(&line.transact(&mute(b, true).encode()).unwrap()).unwrap();
    assert_eq!(
        MuteResponse::decode(&answer.data).control,
        control::SUB_DEVICE
    );
    let bound = MuteResponse {
        control: control::MANAGED_PROXY,
        binding: Some(a),
    };
    assert_eq!(MuteResponse::decode(&bound.encode()), bound);
    assert_eq!(
        MuteResponse::decode(&[]),
        MuteResponse {
            control: 0,
            binding: None
        }
    );
    // An absent device answers nothing; neither is a response answered.
    line.responder(b).unwrap().present = false;
    assert!(line.transact(&mute(b, true).encode()).is_none());
    assert!(line.transact(&[0xCC, 0x01]).is_none());
    let reply = Packet::request(CommandClass::GetResponse, a, pid::DEVICE_INFO, vec![]);
    assert!(line.transact(&reply.encode()).is_none());
    assert_eq!(line.requests, 14);
}

fn get(line: &mut SimLine, to: RdmUid, pid: u16, data: Vec<u8>) -> Packet {
    let request = Packet {
        source: CONTROLLER,
        transaction: 9,
        ..Packet::request(CommandClass::Get, to, pid, data)
    };
    Packet::decode(&line.transact(&request.encode()).unwrap()).unwrap()
}

fn set(line: &mut SimLine, to: RdmUid, pid: u16, data: Vec<u8>) -> Option<Packet> {
    let request = Packet {
        source: CONTROLLER,
        ..Packet::request(CommandClass::Set, to, pid, data)
    };
    line.transact(&request.encode())
        .map(|b| Packet::decode(&b).unwrap())
}

fn rich(uid: RdmUid) -> Responder {
    let mut r = Responder::new(uid, "Spot 700");
    r.sensors.push(Sensor {
        definition: SensorDefinition {
            number: 0,
            kind: 0,
            unit: 1,
            prefix: 0,
            range: (-40, 150),
            normal: (0, 80),
            recorded_support: 3,
            description: "Head".into(),
        },
        value: SensorValue {
            number: 0,
            present: 45,
            lowest: 20,
            highest: 60,
            recorded: 0,
        },
    });
    r.slot_names.insert(0, "Intensity".into());
    r.slot_defaults.insert(0, 0);
    r.status_descriptions.insert(0x0001, "Cal fail".into());
    r.manufacturer_pids.insert(
        0x8001,
        (
            ParameterDescription {
                pid: 0x8001,
                pdl_size: 2,
                data_type: DataType::SignedWord,
                command_class: 3,
                unit: 0,
                prefix: 0,
                min: 0xFFFF_FF9C,
                max: 100,
                default: 0,
                description: "Fan trim".into(),
            },
            vec![0xFF, 0xF6],
        ),
    );
    r
}

/// Every E1.20 parameter in 19 §2.3 is answered by the responder. GET for
/// everything that can be read; SET-only parameters refuse GET properly.
#[test]
fn every_required_parameter_is_answered() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = SimLine::new(vec![rich(uid)]);
    for &p in pid::REQUIRED {
        if matches!(
            p,
            pid::DISC_UNIQUE_BRANCH | pid::DISC_MUTE | pid::DISC_UN_MUTE
        ) {
            continue;
        }
        let data = match p {
            pid::DMX_PERSONALITY_DESCRIPTION | pid::SELF_TEST_DESCRIPTION => vec![1],
            pid::SENSOR_DEFINITION | pid::SENSOR_VALUE => vec![0],
            pid::SLOT_DESCRIPTION => vec![0, 0],
            pid::STATUS_MESSAGES => vec![status::ADVISORY],
            pid::STATUS_ID_DESCRIPTION => vec![0, 1],
            pid::PARAMETER_DESCRIPTION => vec![0x80, 0x01],
            _ => vec![],
        };
        let r = get(&mut line, uid, p, data);
        assert_eq!(
            (r.transaction, r.destination, r.command_class),
            (9, CONTROLLER, CommandClass::GetResponse)
        );
        let expected = if matches!(p, pid::RESET_DEVICE | pid::RECORD_SENSORS) {
            Some(ResponseType::Nack)
        } else {
            Some(ResponseType::Ack)
        };
        assert_eq!(r.response_type(), expected, "{}", pid::name(p).unwrap());
        if expected == Some(ResponseType::Nack) {
            assert_eq!(r.nack_reason(), Some(NackReason::UnsupportedCommandClass));
        } else {
            assert_eq!(
                r.pid,
                if p == pid::QUEUED_MESSAGE {
                    pid::STATUS_MESSAGES
                } else {
                    p
                }
            );
        }
    }
    let info = DeviceInfo::decode(&get(&mut line, uid, pid::DEVICE_INFO, vec![]).data).unwrap();
    assert_eq!(
        info,
        DeviceInfo {
            protocol_version: 0x0100,
            model: 1,
            category: 0x0101,
            software_version: 1,
            footprint: 8,
            personality: (1, 2),
            start_address: 1,
            sub_device_count: 0,
            sensor_count: 1,
        }
    );
    assert_eq!(info.encode().len(), 19);
    assert_eq!(
        text(&get(&mut line, uid, pid::DEVICE_MODEL_DESCRIPTION, vec![]).data),
        "Spot 700"
    );
    let supported = u16s(&get(&mut line, uid, pid::SUPPORTED_PARAMETERS, vec![]).data);
    assert!(supported.contains(&0x8001) && supported.contains(&pid::SENSOR_VALUE));
    assert!(supported.windows(2).all(|w| w[0] < w[1]));
    // What the responder does not have, it refuses with the right reason.
    let unknown = get(&mut line, uid, 0x7ABC, vec![]);
    assert_eq!(unknown.nack_reason(), Some(NackReason::UnknownPid));
    for (p, data) in [
        (pid::SENSOR_VALUE, vec![3]),
        (pid::DMX_PERSONALITY_DESCRIPTION, vec![0]),
        (pid::DMX_PERSONALITY_DESCRIPTION, vec![3]),
        (pid::SLOT_DESCRIPTION, vec![0, 5]),
        (pid::STATUS_ID_DESCRIPTION, vec![0, 9]),
        (pid::SELF_TEST_DESCRIPTION, vec![9]),
        (pid::PARAMETER_DESCRIPTION, vec![0x80, 0x02]),
        (pid::STATUS_MESSAGES, vec![0x07]),
    ] {
        let r = get(&mut line, uid, p, data);
        assert_eq!(
            r.nack_reason(),
            Some(NackReason::DataOutOfRange),
            "{}",
            pid::name(p).unwrap()
        );
    }
    let r = get(&mut line, uid, pid::SENSOR_VALUE, vec![]);
    assert_eq!(r.nack_reason(), Some(NackReason::FormatError));
}

/// A manufacturer's parameter, presented from its description alone.
#[test]
fn manufacturer_parameters_are_presented_from_their_description() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = SimLine::new(vec![rich(uid)]);
    let d = ParameterDescription::decode(
        &get(&mut line, uid, pid::PARAMETER_DESCRIPTION, vec![0x80, 0x01]).data,
    )
    .unwrap();
    assert_eq!(
        (d.pid, d.description.as_str(), d.data_type),
        (0x8001, "Fan trim", DataType::SignedWord)
    );
    assert_eq!(
        (d.limit(d.min), d.limit(d.max)),
        (-100, 100),
        "a signed word's limits sign-extend"
    );
    let value = get(&mut line, uid, 0x8001, vec![]).data;
    assert_eq!(d.present(&value), ParamValue::Number(-10));
    assert!(d.in_range(-10) && !d.in_range(-101) && !d.in_range(101));
    assert!(d.gettable() && d.settable());
    assert_eq!(
        set(&mut line, uid, 0x8001, vec![0, 50])
            .unwrap()
            .response_type(),
        Some(ResponseType::Ack)
    );
    assert_eq!(get(&mut line, uid, 0x8001, vec![]).data, vec![0, 50]);
    assert_eq!(
        set(&mut line, uid, 0x8001, vec![50]).unwrap().nack_reason(),
        Some(NackReason::FormatError)
    );
    assert!(pid::is_manufacturer(0x8001) && pid::is_manufacturer(0xFFDF));
    assert!(!pid::is_manufacturer(0x7FFF) && !pid::is_manufacturer(0xFFE0));

    // Each data type reads as it should; a read-only parameter refuses SET.
    let of = |data_type, min: u32, max: u32| ParameterDescription {
        data_type,
        min,
        max,
        command_class: 1,
        ..d.clone()
    };
    assert_eq!(
        of(DataType::SignedByte, 0xFF, 0x7F).present(&[0xFE]),
        ParamValue::Number(-2)
    );
    assert_eq!(
        of(DataType::UnsignedByte, 0, 0xFF).present(&[0xFE]),
        ParamValue::Number(254)
    );
    assert_eq!(of(DataType::SignedByte, 0xF0, 0x7F).limit(0xF0), -16);
    assert_eq!(
        of(DataType::UnsignedWord, 0, 0xFFFF).present(&[0xFF, 0xFE]),
        ParamValue::Number(65_534)
    );
    assert_eq!(
        of(DataType::SignedDword, 0, 0).present(&[0xFF, 0xFF, 0xFF, 0xFE]),
        ParamValue::Number(-2)
    );
    assert_eq!(
        of(DataType::SignedDword, 0x8000_0000, 0).limit(0x8000_0000),
        -2_147_483_648
    );
    assert_eq!(
        of(DataType::UnsignedDword, 0, 0).present(&[0xFF, 0xFF, 0xFF, 0xFE]),
        ParamValue::Number(4_294_967_294)
    );
    assert_eq!(
        of(DataType::UnsignedDword, 0, 0).limit(0xFFFF_FFFE),
        4_294_967_294
    );
    assert_eq!(
        of(DataType::Ascii, 0, 0).present(b"Hi\0x"),
        ParamValue::Text("Hi".into())
    );
    assert_eq!(
        of(DataType::UnsignedWord, 0, 0).present(&[1]),
        ParamValue::Bytes(vec![1]),
        "wrong size"
    );
    assert_eq!(
        of(DataType::BitField, 0, 0).present(&[1, 2]),
        ParamValue::Bytes(vec![1, 2])
    );
    let read_only = of(DataType::UnsignedWord, 0, 10);
    assert!(read_only.gettable() && !read_only.settable());
    line.responder(uid)
        .unwrap()
        .manufacturer_pids
        .insert(0x8002, (read_only, vec![0, 1]));
    assert_eq!(
        set(&mut line, uid, 0x8002, vec![0, 2])
            .unwrap()
            .nack_reason(),
        Some(NackReason::UnsupportedCommandClass)
    );
    let write_only = ParameterDescription {
        command_class: 2,
        ..d.clone()
    };
    line.responder(uid)
        .unwrap()
        .manufacturer_pids
        .insert(0x8003, (write_only, vec![0, 1]));
    assert_eq!(
        get(&mut line, uid, 0x8003, vec![]).nack_reason(),
        Some(NackReason::UnsupportedCommandClass)
    );
    for t in 0..=8 {
        assert_eq!(DataType::from_code(t).code(), t);
    }
    assert_eq!(DataType::from_code(0x42), DataType::Other(0x42));
    assert_eq!(DataType::Other(0x42).code(), 0x42);
    assert_eq!(ParameterDescription::decode(&d.encode()).unwrap(), d);
    assert_eq!(d.encode()[5], 0, "the obsolete type byte");
}

#[test]
fn setting_parameters() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = SimLine::new(vec![rich(uid)]);
    let ack = |p: Option<Packet>| p.unwrap().response_type();
    assert_eq!(
        ack(set(
            &mut line,
            uid,
            pid::DMX_START_ADDRESS,
            vec![0x01, 0x00]
        )),
        Some(ResponseType::Ack)
    );
    assert_eq!(
        ack(set(&mut line, uid, pid::DMX_PERSONALITY, vec![2])),
        Some(ResponseType::Ack)
    );
    let info = DeviceInfo::decode(&get(&mut line, uid, pid::DEVICE_INFO, vec![]).data).unwrap();
    assert_eq!(
        (info.start_address, info.personality, info.footprint),
        (256, (2, 2), 16)
    );
    for (p, data, reason) in [
        (
            pid::DMX_START_ADDRESS,
            vec![0, 0],
            NackReason::DataOutOfRange,
        ),
        (
            pid::DMX_START_ADDRESS,
            vec![0x02, 0x01],
            NackReason::DataOutOfRange,
        ),
        (pid::DMX_START_ADDRESS, vec![1], NackReason::FormatError),
        (pid::DMX_PERSONALITY, vec![0], NackReason::DataOutOfRange),
        (pid::DMX_PERSONALITY, vec![3], NackReason::DataOutOfRange),
        (pid::IDENTIFY_DEVICE, vec![2], NackReason::DataOutOfRange),
        (pid::IDENTIFY_DEVICE, vec![], NackReason::FormatError),
        (pid::RESET_DEVICE, vec![0x02], NackReason::DataOutOfRange),
        (pid::RESET_DEVICE, vec![], NackReason::FormatError),
        (pid::DISPLAY_LEVEL, vec![1, 2], NackReason::FormatError),
        (
            pid::DEVICE_INFO,
            vec![],
            NackReason::UnsupportedCommandClass,
        ),
        (0x7ABC, vec![], NackReason::UnknownPid),
    ] {
        assert_eq!(
            set(&mut line, uid, p, data).unwrap().nack_reason(),
            Some(reason),
            "{p:#06x}"
        );
    }
    assert_eq!(
        set(&mut line, uid, pid::DMX_START_ADDRESS, vec![0x02, 0x00])
            .unwrap()
            .response_type(),
        Some(ResponseType::Ack),
        "512 is the last"
    );
    set(
        &mut line,
        uid,
        pid::DEVICE_LABEL,
        b"Stage left \xE2\x80\x94 boom".to_vec(),
    );
    assert_eq!(
        text(&get(&mut line, uid, pid::DEVICE_LABEL, vec![]).data),
        "Stage left — boom"
    );
    set(&mut line, uid, pid::IDENTIFY_DEVICE, vec![1]);
    set(&mut line, uid, pid::DISPLAY_LEVEL, vec![64]);
    assert_eq!(
        get(&mut line, uid, pid::IDENTIFY_DEVICE, vec![]).data,
        vec![1]
    );
    assert_eq!(
        get(&mut line, uid, pid::DISPLAY_LEVEL, vec![]).data,
        vec![64]
    );
    set(&mut line, uid, pid::RESET_DEVICE, vec![0xFF]);
    set(&mut line, uid, pid::RESET_DEVICE, vec![0x01]);
    assert_eq!(line.responder(uid).unwrap().resets, 2);

    // Sensors: reset keeps the present reading as the new extremes; record
    // keeps it as the recorded value. 0xFF is every sensor.
    let v = SensorValue::decode(
        &set(&mut line, uid, pid::SENSOR_VALUE, vec![0])
            .unwrap()
            .data,
    )
    .unwrap();
    assert_eq!(
        v,
        SensorValue {
            number: 0,
            present: 45,
            lowest: 45,
            highest: 45,
            recorded: 45
        }
    );
    line.responder(uid).unwrap().sensors[0].value.present = 50;
    assert!(
        set(&mut line, uid, pid::RECORD_SENSORS, vec![0])
            .unwrap()
            .data
            .is_empty()
    );
    assert_eq!(
        SensorValue::decode(&get(&mut line, uid, pid::SENSOR_VALUE, vec![0]).data)
            .unwrap()
            .recorded,
        50
    );
    line.responder(uid).unwrap().sensors[0].value.present = 55;
    set(&mut line, uid, pid::RECORD_SENSORS, vec![0xFF]);
    assert_eq!(
        SensorValue::decode(&get(&mut line, uid, pid::SENSOR_VALUE, vec![0]).data)
            .unwrap()
            .lowest,
        45,
        "record leaves extremes"
    );
    let all = set(&mut line, uid, pid::SENSOR_VALUE, vec![0xFF]).unwrap();
    assert_eq!(
        SensorValue::decode(&all.data).unwrap(),
        SensorValue {
            number: 0xFF,
            ..SensorValue::default()
        }
    );
    assert_eq!(
        SensorValue::decode(&get(&mut line, uid, pid::SENSOR_VALUE, vec![0]).data)
            .unwrap()
            .lowest,
        55
    );

    // A broadcast SET is obeyed by everyone and answered by no one.
    let other = RdmUid::new(0x4150, 2);
    line.responders.push(Responder::new(other, "Wash"));
    assert!(set(&mut line, RdmUid::ALL, pid::DMX_START_ADDRESS, vec![0, 99]).is_none());
    assert!(
        set(
            &mut line,
            RdmUid::all_of(0x4150),
            pid::IDENTIFY_DEVICE,
            vec![0]
        )
        .is_none()
    );
    for u in [uid, other] {
        assert_eq!(
            get(&mut line, u, pid::DMX_START_ADDRESS, vec![]).data,
            vec![0, 99]
        );
    }
    // No footprint, no start address.
    line.responder(other).unwrap().personalities[0].footprint = 0;
    assert_eq!(
        get(&mut line, other, pid::DMX_START_ADDRESS, vec![]).data,
        vec![0xFF, 0xFF]
    );
}

#[test]
fn long_answers_overflow_and_queued_messages_are_kept() {
    let uid = RdmUid::new(0x4150, 1);
    let mut r = rich(uid);
    let (d, v) = r.manufacturer_pids[&0x8001].clone();
    for p in 0x8100..0x8100 + 220 {
        r.manufacturer_pids.insert(
            p,
            (
                ParameterDescription {
                    pid: p,
                    ..d.clone()
                },
                v.clone(),
            ),
        );
    }
    r.queued.push_back((pid::DMX_START_ADDRESS, vec![0, 7]));
    r.queued.push_back((pid::DEVICE_LABEL, b"moved".to_vec()));
    r.ack_timers = 1;
    let mut line = SimLine::new(vec![r]);

    // A SET is answered at once, even while GETs are being deferred.
    let now = set(&mut line, uid, pid::IDENTIFY_DEVICE, vec![0]).unwrap();
    assert_eq!(now.response_type(), Some(ResponseType::Ack));
    // Not ready: ask again in a tenth of a second.
    let wait = get(&mut line, uid, pid::SUPPORTED_PARAMETERS, vec![]);
    assert_eq!(
        (wait.response_type(), wait.data.clone()),
        (Some(ResponseType::AckTimer), vec![0, 1])
    );
    // Then in pieces: overflow, overflow, done. Joined, they are the list.
    let mut all = Vec::new();
    let mut kinds = Vec::new();
    loop {
        let piece = get(&mut line, uid, pid::SUPPORTED_PARAMETERS, vec![]);
        assert!(piece.data.len() <= 231);
        all.extend(piece.data.clone());
        kinds.push(piece.response_type().unwrap());
        if piece.response_type() != Some(ResponseType::AckOverflow) {
            break;
        }
    }
    assert_eq!(
        kinds,
        vec![
            ResponseType::AckOverflow,
            ResponseType::AckOverflow,
            ResponseType::Ack
        ]
    );
    assert!(u16s(&all).len() > 220);
    assert!(
        u16s(&all).windows(2).all(|w| w[0] < w[1]),
        "no piece lost or repeated"
    );
    // A different request abandons the rest; asking again starts over.
    let first = get(&mut line, uid, pid::SUPPORTED_PARAMETERS, vec![]);
    get(&mut line, uid, pid::DEVICE_INFO, vec![]);
    assert_eq!(
        get(&mut line, uid, pid::SUPPORTED_PARAMETERS, vec![]).data,
        first.data
    );

    // One byte over is still two pieces.
    let (d, _) = line.responder(uid).unwrap().manufacturer_pids[&0x8001].clone();
    line.responder(uid)
        .unwrap()
        .manufacturer_pids
        .insert(0x8FFF, (d, vec![5; 232]));
    let first = get(&mut line, uid, 0x8FFF, vec![]);
    let last = get(&mut line, uid, 0x8FFF, vec![]);
    assert_eq!(
        (
            first.response_type(),
            first.data.len(),
            last.response_type(),
            last.data
        ),
        (
            Some(ResponseType::AckOverflow),
            231,
            Some(ResponseType::Ack),
            vec![5]
        )
    );

    // Every response carries the message count; QUEUED_MESSAGE drains it in
    // order, then answers with an empty status.
    assert_eq!(first.message_count, 2);
    let m = get(&mut line, uid, pid::QUEUED_MESSAGE, vec![status::ADVISORY]);
    assert_eq!(
        (m.pid, m.data, m.message_count),
        (pid::DMX_START_ADDRESS, vec![0, 7], 1)
    );
    let m = get(&mut line, uid, pid::QUEUED_MESSAGE, vec![status::ADVISORY]);
    assert_eq!((m.pid, m.message_count), (pid::DEVICE_LABEL, 0));
    let m = get(&mut line, uid, pid::QUEUED_MESSAGE, vec![status::ADVISORY]);
    assert_eq!((m.pid, m.data.len()), (pid::STATUS_MESSAGES, 0));
}

#[test]
fn status_messages_are_collected_once_and_can_be_asked_again() {
    let uid = RdmUid::new(0x4150, 1);
    let mut r = Responder::new(uid, "Dimmer");
    let msg = |kind, id| StatusMessage {
        sub_device: 0,
        kind,
        id,
        data1: 1,
        data2: -2,
    };
    r.status = vec![
        msg(status::ADVISORY, 1),
        msg(status::WARNING, 2),
        msg(status::ERROR, 3),
    ];
    let mut line = SimLine::new(vec![r]);
    let got = StatusMessage::decode_all(
        &get(&mut line, uid, pid::STATUS_MESSAGES, vec![status::WARNING]).data,
    );
    assert_eq!(
        got,
        vec![msg(status::WARNING, 2), msg(status::ERROR, 3)],
        "warnings and worse"
    );
    let again = StatusMessage::decode_all(
        &get(
            &mut line,
            uid,
            pid::STATUS_MESSAGES,
            vec![status::GET_LAST_MESSAGE],
        )
        .data,
    );
    assert_eq!(again, got);
    assert!(
        get(&mut line, uid, pid::STATUS_MESSAGES, vec![status::WARNING])
            .data
            .is_empty(),
        "collected"
    );
    assert!(
        get(
            &mut line,
            uid,
            pid::STATUS_MESSAGES,
            vec![status::GET_LAST_MESSAGE]
        )
        .data
        .is_empty(),
        "the last answer was empty, and is resent as it was"
    );
    assert!(
        get(&mut line, uid, pid::STATUS_MESSAGES, vec![status::NONE])
            .data
            .is_empty()
    );
    let rest = get(&mut line, uid, pid::STATUS_MESSAGES, vec![status::ADVISORY]).data;
    assert_eq!(
        StatusMessage::decode_all(&rest),
        vec![msg(status::ADVISORY, 1)]
    );
    assert_eq!(rest.len(), 9);
    assert_eq!(
        StatusMessage::decode_all(&[0; 13]).len(),
        1,
        "a partial entry is ignored"
    );
}

#[test]
fn sub_devices_are_addressed() {
    let uid = RdmUid::new(0x4150, 1);
    let mut r = Responder::new(uid, "Rack");
    for n in 1..=12 {
        let info = DeviceInfo {
            footprint: 1,
            start_address: n,
            personality: (1, 1),
            ..DeviceInfo::default()
        };
        r.sub_devices.insert(
            n,
            SubDevice {
                info,
                label: format!("Ch {n}"),
                identify: false,
            },
        );
    }
    let mut line = SimLine::new(vec![r]);
    assert_eq!(
        DeviceInfo::decode(&get(&mut line, uid, pid::DEVICE_INFO, vec![]).data)
            .unwrap()
            .sub_device_count,
        12
    );
    let on = |sub, class, pid, data| Packet {
        sub_device: sub,
        source: CONTROLLER,
        ..Packet::request(class, uid, pid, data)
    };
    let ask = |line: &mut SimLine, p: Packet| {
        Packet::decode(&line.transact(&p.encode()).unwrap()).unwrap()
    };
    let r = ask(
        &mut line,
        on(7, CommandClass::Get, pid::DMX_START_ADDRESS, vec![]),
    );
    assert_eq!((r.sub_device, r.data), (7, vec![0, 7]));
    assert_eq!(
        text(
            &ask(
                &mut line,
                on(7, CommandClass::Get, pid::DEVICE_LABEL, vec![])
            )
            .data
        ),
        "Ch 7"
    );
    ask(
        &mut line,
        on(7, CommandClass::Set, pid::DMX_START_ADDRESS, vec![0, 100]),
    );
    ask(
        &mut line,
        on(7, CommandClass::Set, pid::DEVICE_LABEL, b"Spare".to_vec()),
    );
    assert_eq!(
        DeviceInfo::decode(
            &ask(
                &mut line,
                on(7, CommandClass::Get, pid::DEVICE_INFO, vec![])
            )
            .data
        )
        .unwrap()
        .start_address,
        100
    );
    assert_eq!(
        text(
            &ask(
                &mut line,
                on(7, CommandClass::Get, pid::DEVICE_LABEL, vec![])
            )
            .data
        ),
        "Spare"
    );
    for (p, reason) in [
        (
            on(13, CommandClass::Get, pid::DEVICE_INFO, vec![]),
            NackReason::SubDeviceOutOfRange,
        ),
        (
            on(7, CommandClass::Get, pid::LAMP_HOURS, vec![]),
            NackReason::UnknownPid,
        ),
        (
            on(7, CommandClass::Set, pid::LAMP_HOURS, vec![]),
            NackReason::UnknownPid,
        ),
        (
            on(7, CommandClass::Set, pid::DMX_START_ADDRESS, vec![0, 0]),
            NackReason::DataOutOfRange,
        ),
        (
            on(7, CommandClass::Set, pid::DMX_START_ADDRESS, vec![0]),
            NackReason::FormatError,
        ),
        (
            on(
                ALL_SUB_DEVICES,
                CommandClass::Get,
                pid::IDENTIFY_DEVICE,
                vec![],
            ),
            NackReason::SubDeviceOutOfRange,
        ),
    ] {
        assert_eq!(ask(&mut line, p).nack_reason(), Some(reason));
    }
    // Every sub-device at once, SET only.
    let all = ask(
        &mut line,
        on(
            ALL_SUB_DEVICES,
            CommandClass::Set,
            pid::IDENTIFY_DEVICE,
            vec![1],
        ),
    );
    assert_eq!(all.response_type(), Some(ResponseType::Ack));
    for n in [1, 12] {
        assert_eq!(
            ask(
                &mut line,
                on(n, CommandClass::Get, pid::IDENTIFY_DEVICE, vec![])
            )
            .data,
            vec![1]
        );
    }
}

#[test]
fn parameter_data_round_trips() {
    let def = SensorDefinition {
        number: 2,
        kind: 1,
        unit: 2,
        prefix: 0x03,
        range: (-1000, 30_000),
        normal: (11_000, 13_000),
        recorded_support: 1,
        description: "12 V rail".into(),
    };
    assert_eq!(SensorDefinition::decode(&def.encode()).unwrap(), def);
    assert_eq!(def.encode().len(), 13 + 9);
    assert!((def.scaled(12_000) - 12.0).abs() < 1e-9, "millivolts");
    assert!(
        def.out_of_range(30_001)
            && def.out_of_range(-1001)
            && !def.out_of_range(30_000)
            && !def.out_of_range(-1000)
    );
    let kilo = SensorDefinition {
        prefix: 0x13,
        ..def.clone()
    };
    assert!((kilo.scaled(2) - 2000.0).abs() < 1e-9);
    let odd = SensorDefinition {
        prefix: 0x42,
        ..def
    };
    assert!(
        (odd.scaled(7) - 7.0).abs() < 1e-9,
        "an unknown prefix is taken as none"
    );
    assert_eq!(meros_rdm::params::prefix_exponent(0x04), Some(-6));
    assert_eq!(meros_rdm::params::prefix_exponent(0x1A), Some(24));
    let v = SensorValue {
        number: 1,
        present: -5,
        lowest: -9,
        highest: 300,
        recorded: 7,
    };
    assert_eq!(SensorValue::decode(&v.encode()).unwrap(), v);
    assert!(SensorValue::decode(&v.encode()[..8]).is_err());
    assert!(DeviceInfo::decode(&[0; 18]).is_err());

    // Text: at most 32 bytes, stopping at a NUL, never split in a character.
    assert_eq!(text(b"Label\0\0junk"), "Label");
    assert_eq!(text(&[b'x'; 40]).len(), 32);
    let s = "é".repeat(20);
    assert_eq!(text_bytes(&s).len(), 32);
    assert_eq!(text_bytes(&format!("a{s}")).len(), 31);
    assert_eq!(u16s(&[0, 1, 0x80, 0x01, 9]), vec![1, 0x8001]);
}
