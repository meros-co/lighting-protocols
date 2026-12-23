// SPDX-License-Identifier: MIT
//! The controller against simulated lines: discovery, parameters, queued
//! messages, sub-devices and the time budget.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    clippy::too_many_lines,
    clippy::panic
)]

use meros_rdm::budget::{BudgetMode, BurstNeedsConfirmation, Kind, RdmTiming};
use meros_rdm::controller::{ABSENT_AFTER, Exchange, TickReport};
use meros_rdm::discovery::encode_response;
use meros_rdm::packet::ALL_SUB_DEVICES;
use meros_rdm::params::{DataType, DeviceInfo, ParamValue, ParameterDescription, u16s};
use meros_rdm::responder::SubDevice;
use meros_rdm::{
    CommandClass, Completed, Controller, Discovery, NackReason, Outcome, Packet, RdmLine, RdmUid,
    Request, Responder, ResponseType, SimLine, pid,
};

const US: f64 = 1e-6;

/// A rig of `n` responders with scattered UIDs, the same every run.
fn rig(n: usize, seed: u64) -> Vec<Responder> {
    let mut x = seed;
    (0..n)
        .map(|i| {
            x = x
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let uid = RdmUid::from_u64(x >> 16);
            let uid = RdmUid::new(uid.manufacturer, uid.device.min(0xFFFF_FFFE));
            Responder::new(uid, &format!("Fixture {i}"))
        })
        .collect()
}

fn controller(mode: BudgetMode) -> Controller {
    let mut c = Controller::new(RdmUid::new(0x7FF0, 1));
    c.budget.set_mode(mode, false, false).unwrap();
    c
}

/// Tick until nothing is left to do, with a long gap: returns the ticks.
fn settle(c: &mut Controller, line: &mut SimLine, t: &mut f64) -> usize {
    let mut ticks = 0;
    while (c.discovery.running() || c.pending() > 0) && ticks < 10_000 {
        c.tick(*t, 1_000_000, 0, line);
        *t += 1.0;
        ticks += 1;
    }
    ticks
}

fn uids(line: &SimLine) -> std::collections::BTreeSet<RdmUid> {
    line.responders.iter().map(|r| r.uid).collect()
}

#[test]
fn discovery_finds_every_device() {
    let mut responders = rig(200, 7);
    responders[57].mutes = false;
    let stubborn = responders[57].uid;
    let mut line = SimLine::new(responders);
    let mut c = controller(BudgetMode::Burst);
    let mut t = 0.0;

    // Full discovery finds every device, including the one that will not
    // mute, which is reported by UID.
    c.discovery.full();
    settle(&mut c, &mut line, &mut t);
    assert_eq!(c.discovery.found, uids(&line));
    assert_eq!(
        c.discovery.non_muting.iter().copied().collect::<Vec<_>>(),
        vec![stubborn]
    );
    assert!(c.discovery.conflicts.is_empty());
    let mut new = c.discovery.take_new();
    new.sort();
    assert_eq!(new, uids(&line).into_iter().collect::<Vec<_>>());
    assert!(c.discovery.take_new().is_empty(), "each once");
    // Its cost is what the estimate said it would be, near enough to plan by.
    let spent = c.discovery.transactions;
    let estimate = Discovery::estimate(200);
    assert!(
        spent * 4 > estimate * 3 && spent * 3 < estimate * 4,
        "{spent} against {estimate}"
    );

    // Nothing new: incremental discovery costs three transactions — one for
    // the whole range, two around the device that will not be quiet.
    c.discovery.incremental();
    settle(&mut c, &mut line, &mut t);
    assert_eq!(c.discovery.transactions, 3);
    assert!(c.discovery.take_new().is_empty());

    // A fixture is plugged in: incremental discovery finds just that.
    let plugged = RdmUid::new(0x4150, 0x00AB_CDEF);
    line.responders.push(Responder::new(plugged, "New"));
    c.discovery.incremental();
    settle(&mut c, &mut line, &mut t);
    assert_eq!(c.discovery.take_new(), vec![plugged]);
    assert!(
        c.discovery.transactions < 60,
        "{}",
        c.discovery.transactions
    );
    assert_eq!(c.discovery.known.len(), 201);

    // A fixture power-cycles and forgets it was muted: it is found again,
    // muted again, and not mistaken for one that will not mute.
    line.responder(plugged).unwrap().muted = false;
    c.discovery.incremental();
    settle(&mut c, &mut line, &mut t);
    assert!(c.discovery.take_new().is_empty(), "not new");
    assert!(!c.discovery.non_muting.contains(&plugged));
    // And again in the next sweep: still not mistaken.
    line.responder(plugged).unwrap().muted = false;
    c.discovery.incremental();
    settle(&mut c, &mut line, &mut t);
    assert!(!c.discovery.non_muting.contains(&plugged));

    // The steady-state cost does not grow with the rig.
    let mut small = SimLine::new(rig(20, 99));
    let mut c2 = controller(BudgetMode::Burst);
    c2.discovery.full();
    settle(&mut c2, &mut small, &mut t);
    c2.discovery.incremental();
    settle(&mut c2, &mut small, &mut t);
    assert_eq!(c2.discovery.transactions, 1);

    // Starting incremental discovery during a sweep changes nothing.
    c2.discovery.full();
    c2.discovery.incremental();
    assert_eq!(c2.discovery.next().unwrap().pid, pid::DISC_UN_MUTE);

    // Full discovery un-mutes everything and finds it again.
    c.discovery.full();
    settle(&mut c, &mut line, &mut t);
    assert_eq!(c.discovery.found, uids(&line));
    assert_eq!(c.discovery.take_new().len(), 201);
}

fn branch_of(p: &Packet) -> (u64, u64) {
    assert_eq!(p.pid, pid::DISC_UNIQUE_BRANCH, "expected a branch");
    let (lo, hi) = meros_rdm::discovery::branch_range(p).unwrap();
    (lo.to_u64(), hi.to_u64())
}

/// Step by step: a collision that decodes with a valid checksum is caught
/// by the range check, and one naming a device that does not exist by the
/// mute nobody answers. Either way the branch is split, lower half first.
#[test]
fn collisions_that_decode_are_not_believed() {
    let top = 0xFFFF_FFFF_FFFF_u64;
    let mid = top / 2;
    let mut d = Discovery::default();
    d.full();
    assert_eq!(d.next().unwrap().pid, pid::DISC_UN_MUTE);
    d.answer(None);
    assert_eq!(branch_of(&d.next().unwrap()), (0, top));
    d.answer(Some(&[0xFE, 0xAA, 0x12]));
    assert_eq!(branch_of(&d.next().unwrap()), (0, mid), "lower half first");

    // A clean answer naming a UID above this branch: split again.
    d.answer(Some(&encode_response(RdmUid::from_u64(mid + 5), 7)));
    assert_eq!(branch_of(&d.next().unwrap()), (0, mid / 2));

    // A clean answer inside the branch that nobody owns: muted twice, no
    // answer, and the branch is split instead of believed.
    let phantom = RdmUid::from_u64(42);
    d.answer(Some(&encode_response(phantom, 7)));
    for _ in 0..2 {
        let m = d.next().unwrap();
        assert_eq!((m.pid, m.destination), (pid::DISC_MUTE, phantom));
        d.answer(None);
    }
    assert_eq!(branch_of(&d.next().unwrap()), (0, mid / 4));
    assert!(!d.known.contains(&phantom));

    // A mute answered cleanly, but by someone else: not believed either.
    let real = RdmUid::from_u64(7);
    d.answer(Some(&encode_response(real, 7)));
    let impostor = Packet::request(CommandClass::Discovery, RdmUid::MIN, pid::DISC_MUTE, vec![])
        .reply(RdmUid::from_u64(8), ResponseType::Ack, vec![0, 0]);
    d.answer(Some(&impostor.encode()));
    assert!(d.conflicts.contains(&real));

    // Starting an incremental sweep in the middle of this one changes nothing.
    let before = d.next();
    d.incremental();
    assert_eq!(d.next(), before);

    // Against a real line, the same forgeries still leave every device found.
    let mut line = SimLine::new(rig(30, 3));
    let mut c = controller(BudgetMode::Burst);
    let mut t = 0.0;
    line.forged.push_back(vec![0xFE, 0xAA, 0x12]);
    line.forged
        .push_back(encode_response(RdmUid::from_u64(mid + 5), 7));
    line.forged.push_back(encode_response(phantom, 7));
    c.discovery.full();
    settle(&mut c, &mut line, &mut t);
    assert_eq!(c.discovery.found, uids(&line));
    assert!(!c.discovery.known.contains(&phantom));
    assert!(c.discovery.conflicts.is_empty());
}

/// Two devices sharing a UID are reported as a conflict.
#[test]
fn a_shared_uid_is_a_conflict() {
    let mut responders = rig(10, 5);
    let twin = responders[4].clone();
    responders.push(twin.clone());
    let mut line = SimLine::new(responders);
    let mut c = controller(BudgetMode::Burst);
    let mut t = 0.0;
    c.discovery.full();
    settle(&mut c, &mut line, &mut t);
    assert_eq!(
        c.discovery.conflicts.iter().copied().collect::<Vec<_>>(),
        vec![twin.uid]
    );
    assert_eq!(c.discovery.found.len(), 10);
    // Neither answers a request intelligibly.
    c.submit(Request::get(1, twin.uid, pid::DEVICE_INFO, vec![]));
    settle(&mut c, &mut line, &mut t);
    assert_eq!(c.take_completed()[0].outcome, Outcome::Corrupt);

    // A single UID whose branch answers garbled is a conflict too.
    let mut d = Discovery::default();
    d.full();
    d.answer(None);
    while let Some(p) = d.next() {
        if p.pid != pid::DISC_UNIQUE_BRANCH {
            d.answer(None);
            continue;
        }
        let range = meros_rdm::discovery::branch_range(&p).unwrap();
        // Garbage for any branch holding 0000:00000005; silence elsewhere.
        let five = RdmUid::new(0, 5);
        d.answer((range.0 <= five && five <= range.1).then_some(&[0xFE, 0xAA, 0x00][..]));
    }
    assert_eq!(
        d.conflicts.iter().copied().collect::<Vec<_>>(),
        vec![RdmUid::new(0, 5)]
    );
    assert!(d.transactions > 90, "a binary search down 48 bits");
}

/// Passes requests on, noting each parameter.
struct Spy<'a>(&'a mut SimLine, &'a mut Vec<u16>);
impl RdmLine for Spy<'_> {
    fn transact(&mut self, request: &[u8]) -> Exchange {
        self.1.push(Packet::decode(request).unwrap().pid);
        self.0.transact(request)
    }
}

/// Passes requests on and alters each reply.
struct Liar(SimLine, fn(&mut Packet));
impl RdmLine for Liar {
    fn transact(&mut self, request: &[u8]) -> Exchange {
        let mut e = self.0.transact(request);
        if let Some(mut p) = e.reply.as_deref().and_then(|b| Packet::decode(b).ok()) {
            (self.1)(&mut p);
            e.reply = Some(p.encode());
        }
        e
    }
}

fn run(c: &mut Controller, line: &mut SimLine, requests: Vec<Request>) -> Vec<Completed> {
    for r in requests {
        c.submit(r);
    }
    let mut t = 0.0;
    settle(c, line, &mut t);
    c.take_completed()
}

fn ack(outcome: &Outcome) -> &[u8] {
    match outcome {
        Outcome::Ack(data) => data,
        other => panic!("{other:?}"),
    }
}

#[test]
fn every_parameter_is_covered() {
    let uid = RdmUid::new(0x4150, 1);
    let mut r = Responder::new(uid, "Spot");
    let fan = ParameterDescription {
        pid: 0x8001,
        pdl_size: 2,
        data_type: DataType::UnsignedWord,
        command_class: 3,
        unit: 0,
        prefix: 0,
        min: 0,
        max: 100,
        default: 50,
        description: "Fan".into(),
    };
    for p in 0x8001..0x8001 + 150 {
        r.manufacturer_pids.insert(
            p,
            (
                ParameterDescription {
                    pid: p,
                    ..fan.clone()
                },
                vec![0, 42],
            ),
        );
    }
    r.sensors.push(meros_rdm::responder::Sensor {
        definition: meros_rdm::params::SensorDefinition {
            number: 0,
            kind: 0,
            unit: 1,
            prefix: 0,
            range: (0, 200),
            normal: (0, 80),
            recorded_support: 3,
            description: "Head".into(),
        },
        value: meros_rdm::params::SensorValue::default(),
    });
    r.slot_names.insert(0, "Dimmer".into());
    r.status_descriptions.insert(1, "Lamp".into());
    let mut line = SimLine::new(vec![r]);
    let mut c = controller(BudgetMode::Burst);

    let mut requests = Vec::new();
    for (i, &p) in pid::REQUIRED.iter().enumerate() {
        if matches!(
            p,
            pid::DISC_UNIQUE_BRANCH | pid::DISC_MUTE | pid::DISC_UN_MUTE
        ) {
            continue;
        }
        let data = match p {
            pid::DMX_PERSONALITY_DESCRIPTION | pid::SELF_TEST_DESCRIPTION => vec![1],
            pid::SENSOR_DEFINITION | pid::SENSOR_VALUE => vec![0],
            pid::SLOT_DESCRIPTION | pid::STATUS_ID_DESCRIPTION => {
                vec![0, u8::from(p == pid::STATUS_ID_DESCRIPTION)]
            }
            pid::STATUS_MESSAGES | pid::QUEUED_MESSAGE => vec![2],
            pid::PARAMETER_DESCRIPTION => vec![0x80, 0x01],
            _ => vec![],
        };
        let set_only = matches!(p, pid::RESET_DEVICE | pid::RECORD_SENSORS);
        let request = if set_only {
            Request::set(
                u64::try_from(i).unwrap(),
                uid,
                p,
                if p == pid::RESET_DEVICE {
                    vec![1]
                } else {
                    vec![0]
                },
            )
        } else {
            Request::get(u64::try_from(i).unwrap(), uid, p, data)
        };
        requests.push(request);
    }
    let done = run(&mut c, &mut line, requests.clone());
    assert_eq!(done.len(), requests.len());
    for d in &done {
        assert!(
            matches!(d.outcome, Outcome::Ack(_)),
            "{}: {:?}",
            pid::name(d.request.pid).unwrap(),
            d.outcome
        );
    }
    // Completion is in submission order.
    assert_eq!(
        done.iter().map(|d| d.request.tag).collect::<Vec<_>>(),
        requests.iter().map(|r| r.tag).collect::<Vec<_>>()
    );

    // A list longer than one message arrives in pieces, joined.
    let supported = &done
        .iter()
        .find(|d| d.request.pid == pid::SUPPORTED_PARAMETERS)
        .unwrap()
        .outcome;
    let supported = u16s(ack(supported));
    assert!(supported.len() > 150 && supported.windows(2).all(|w| w[0] < w[1]));

    // Manufacturer parameters: found in the list, described by the device,
    // presented from the description.
    let manufacturer: Vec<u16> = supported
        .into_iter()
        .filter(|&p| pid::is_manufacturer(p))
        .collect();
    assert_eq!(manufacturer.len(), 150);
    let done = run(
        &mut c,
        &mut line,
        vec![
            Request::get(
                1,
                uid,
                pid::PARAMETER_DESCRIPTION,
                manufacturer[3].to_be_bytes().to_vec(),
            ),
            Request::get(2, uid, manufacturer[3], vec![]),
        ],
    );
    let described = ParameterDescription::decode(ack(&done[0].outcome)).unwrap();
    assert_eq!(
        (described.pid, described.description.as_str()),
        (0x8004, "Fan")
    );
    assert_eq!(
        described.present(ack(&done[1].outcome)),
        ParamValue::Number(42)
    );

    // A refusal comes back as one.
    let done = run(
        &mut c,
        &mut line,
        vec![Request::set(1, uid, pid::DMX_START_ADDRESS, vec![0, 0])],
    );
    assert_eq!(done[0].outcome, Outcome::Nack(NackReason::DataOutOfRange));
}

#[test]
fn queued_messages_and_sub_devices() {
    let uid = RdmUid::new(0x4150, 1);
    let mut r = Responder::new(uid, "Rack");
    for n in 1..=12 {
        let info = DeviceInfo {
            footprint: 1,
            personality: (1, 1),
            start_address: n,
            ..DeviceInfo::default()
        };
        r.sub_devices.insert(
            n,
            SubDevice {
                info,
                label: format!("Dimmer {n}"),
                identify: false,
            },
        );
    }
    r.queued.push_back((pid::DMX_START_ADDRESS, vec![0, 9]));
    r.queued.push_back((pid::LAMP_STATE, vec![2]));
    let mut line = SimLine::new(vec![r]);
    let mut c = controller(BudgetMode::Burst);

    // The first answer says two messages wait: both are drained before the
    // next request, in order.
    c.submit(Request::get(1, uid, pid::DEVICE_INFO, vec![]));
    c.submit(Request::get(2, uid, pid::DEVICE_LABEL, vec![]));
    let mut t = 0.0;
    let mut sent = Vec::new();
    while c.pending() > 0 {
        c.tick(t, 1_000_000, 0, &mut Spy(&mut line, &mut sent));
        t += 1.0;
    }
    assert_eq!(
        sent,
        vec![
            pid::DEVICE_INFO,
            pid::QUEUED_MESSAGE,
            pid::QUEUED_MESSAGE,
            pid::DEVICE_LABEL
        ]
    );
    let messages = c.take_messages();
    assert_eq!(
        messages
            .iter()
            .map(|(u, p)| (*u, p.pid, p.data.clone()))
            .collect::<Vec<_>>(),
        vec![
            (uid, pid::DMX_START_ADDRESS, vec![0, 9]),
            (uid, pid::LAMP_STATE, vec![2])
        ]
    );
    let done = c.take_completed();
    let info = DeviceInfo::decode(ack(&done[0].outcome)).unwrap();
    assert_eq!(info.sub_device_count, 12);

    // Sub-devices are enumerated and addressed.
    let requests = (1..=info.sub_device_count)
        .map(|n| Request {
            sub_device: n,
            ..Request::get(u64::from(n), uid, pid::DEVICE_INFO, vec![])
        })
        .collect();
    let done = run(&mut c, &mut line, requests);
    let addresses: Vec<u16> = done
        .iter()
        .map(|d| DeviceInfo::decode(ack(&d.outcome)).unwrap().start_address)
        .collect();
    assert_eq!(addresses, (1..=12).collect::<Vec<_>>());
    let done = run(
        &mut c,
        &mut line,
        vec![
            Request {
                sub_device: ALL_SUB_DEVICES,
                ..Request::set(1, uid, pid::IDENTIFY_DEVICE, vec![1])
            },
            Request {
                sub_device: 13,
                ..Request::get(2, uid, pid::DEVICE_INFO, vec![])
            },
        ],
    );
    assert_eq!(done[0].outcome, Outcome::Ack(vec![]));
    assert_eq!(
        done[1].outcome,
        Outcome::Nack(NackReason::SubDeviceOutOfRange)
    );
    assert!(
        line.responder(uid)
            .unwrap()
            .sub_devices
            .values()
            .all(|s| s.identify)
    );
}

/// `ACK_TIMER` defers a request; other work goes on meanwhile.
#[test]
fn a_deferred_answer_is_asked_for_again_when_due() {
    let a = RdmUid::new(0x4150, 1);
    let b = RdmUid::new(0x4150, 2);
    let mut slow = Responder::new(a, "Slow");
    slow.ack_timers = 1;
    let mut line = SimLine::new(vec![slow, Responder::new(b, "Quick")]);
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, a, pid::DEVICE_LABEL, vec![]));
    c.submit(Request::get(2, b, pid::DEVICE_LABEL, vec![]));
    c.tick(0.0, 1_000_000, 0, &mut line);
    let done = c.take_completed();
    assert_eq!(
        done.iter().map(|d| d.request.tag).collect::<Vec<_>>(),
        vec![2],
        "the quick one finished"
    );
    assert_eq!(c.pending(), 1);
    c.tick(0.05, 1_000_000, 0, &mut line);
    assert!(
        c.take_completed().is_empty(),
        "not due for a tenth of a second"
    );
    c.tick(0.1, 1_000_000, 0, &mut line);
    assert_eq!(c.take_completed()[0].request.tag, 1);
    assert_eq!(c.pending(), 0);
}

/// A device disappearing: timeouts, counted; absent after three in a
/// row, never deleted; one answer brings it back.
#[test]
fn a_device_that_stops_answering_is_marked_absent() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = SimLine::new(vec![Responder::new(uid, "Spot")]);
    let mut c = controller(BudgetMode::Burst);
    line.responder(uid).unwrap().present = false;
    let done = run(
        &mut c,
        &mut line,
        (1..=2)
            .map(|i| Request::get(i, uid, pid::DEVICE_INFO, vec![]))
            .collect(),
    );
    assert!(done.iter().all(|d| d.outcome == Outcome::Timeout));
    assert!(!c.health(uid).absent, "two is not yet absent");
    run(
        &mut c,
        &mut line,
        vec![Request::get(3, uid, pid::DEVICE_INFO, vec![])],
    );
    assert_eq!(ABSENT_AFTER, 3);
    assert!(c.health(uid).absent);
    line.responder(uid).unwrap().present = true;
    run(
        &mut c,
        &mut line,
        vec![Request::get(4, uid, pid::DEVICE_INFO, vec![])],
    );
    let h = c.health(uid);
    assert_eq!((h.absent, h.consecutive, h.comms_errors), (false, 0, 3));

    // A broadcast is sent and never waited for.
    let done = run(
        &mut c,
        &mut line,
        vec![Request::set(5, RdmUid::ALL, pid::IDENTIFY_DEVICE, vec![1])],
    );
    assert_eq!(done[0].outcome, Outcome::Sent);
    assert_eq!(
        line.responder(uid).unwrap().values[&pid::IDENTIFY_DEVICE],
        vec![1]
    );
    assert_eq!(
        c.health(RdmUid::ALL),
        meros_rdm::controller::Health::default()
    );
}

/// Replies that are not the answer to what was asked are not believed.
#[test]
fn a_reply_must_answer_the_request() {
    let uid = RdmUid::new(0x4150, 1);
    let lies: [fn(&mut Packet); 7] = [
        |p| p.source = RdmUid::new(0x4150, 2),
        |p| p.destination = RdmUid::new(0x7FF0, 2),
        |p| p.transaction ^= 1,
        |p| p.sub_device = 1,
        |p| p.command_class = CommandClass::SetResponse,
        |p| p.pid = pid::DEVICE_LABEL,
        |p| p.port = 9,
    ];
    for lie in lies {
        let mut line = Liar(SimLine::new(vec![Responder::new(uid, "Spot")]), lie);
        let mut c = controller(BudgetMode::Burst);
        c.submit(Request::get(1, uid, pid::DEVICE_INFO, vec![]));
        c.tick(0.0, 1_000_000, 0, &mut line);
        assert_eq!(c.take_completed()[0].outcome, Outcome::Corrupt);
    }
    let mut line = Liar(SimLine::new(vec![Responder::new(uid, "Spot")]), |_| {});
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, uid, pid::DEVICE_INFO, vec![]));
    c.tick(0.0, 1_000_000, 0, &mut line);
    assert!(matches!(c.take_completed()[0].outcome, Outcome::Ack(_)));
}

/// Simulated: a full universe at 20 Hz with Burst discovery of
/// fifty devices and a queue of requests. RDM only ever uses the gap after
/// each frame, less the margin, so every frame goes out on time.
///
/// The hardware-in-the-loop half — the analyzer watching a real line — waits
/// for hardware.
#[test]
fn dmx_is_never_disturbed() {
    let mut line = SimLine::new(rig(50, 11));
    let mut c = controller(BudgetMode::Burst);
    c.discovery.full();
    for r in rig(50, 11) {
        c.submit(Request::get(0, r.uid, pid::DEVICE_INFO, vec![]));
    }
    let frame_us = RdmTiming::default().packet_us(513);
    let period_us = 50_000;
    let margin_us = 7_500;
    let mut reports: Vec<TickReport> = Vec::new();
    for k in 0..400 {
        let now = f64::from(k) * f64::from(period_us) * US;
        let r = c.tick(now, period_us, frame_us, &mut line);
        assert!(
            i64::from(frame_us) + i64::from(r.used_us) <= i64::from(period_us - margin_us),
            "tick {k}: the frame and RDM overran into the margin"
        );
        reports.push(r);
    }
    assert!(
        !c.discovery.running() && c.pending() == 0,
        "and the work still gets done"
    );
    assert_eq!(c.discovery.found.len(), 50);
    assert!(reports.iter().all(|r| r.gap_us == 19_740));
    assert!(reports.iter().any(|r| r.transactions > 1));

    // A full universe at 44 Hz leaves no gap: RDM waits, and says so.
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(
        0,
        line.responders[0].uid,
        pid::DEVICE_INFO,
        vec![],
    ));
    let r = c.tick(0.0, 22_727, frame_us, &mut line);
    assert_eq!((r.transactions, r.starved), (0, true));
    assert!(r.gap_us < 0);
}

#[test]
fn budget_modes_limit_the_rate() {
    // Each mode holds its rate over ten seconds of plenty of work and a
    // generous gap: a small universe at 5 Hz.
    let rate = |mode| {
        let mut line = SimLine::new(rig(300, 13));
        let mut c = controller(mode);
        c.discovery.full();
        let mut n = 0;
        for k in 0..50 {
            n += c
                .tick(f64::from(k) * 0.2, 200_000, 1_244, &mut line)
                .transactions;
        }
        n
    };
    assert_eq!(rate(BudgetMode::Off), 0);
    let background = rate(BudgetMode::Background);
    assert!((95..=101).contains(&background), "{background}");
    let active = rate(BudgetMode::Active);
    assert!((900..=1_001).contains(&active), "{active}");
    let burst = rate(BudgetMode::Burst);
    assert!(burst > 1_000, "{burst}: the gap is the only limit");

    // Burst during a show asks first.
    let mut c = controller(BudgetMode::Background);
    assert_eq!(
        c.budget.set_mode(BudgetMode::Burst, true, false),
        Err(BurstNeedsConfirmation)
    );
    assert_eq!(c.budget.mode(), BudgetMode::Background);
    assert_eq!(c.budget.set_mode(BudgetMode::Burst, true, true), Ok(()));
    assert_eq!(c.budget.set_mode(BudgetMode::Active, true, false), Ok(()));
    assert_eq!(BudgetMode::default(), BudgetMode::Background);
}

/// The worst case is measured as well as worked out: a line slower than the
/// arithmetic raises it.
#[test]
fn a_slow_line_raises_the_worst_case() {
    let timing = RdmTiming::default();
    let get = Packet::request(
        CommandClass::Get,
        RdmUid::new(1, 1),
        pid::DEVICE_INFO,
        vec![],
    );
    let branch = meros_rdm::discovery::branch(RdmUid::MIN, RdmUid::ALL);
    let broadcast = Packet::request(
        CommandClass::Set,
        RdmUid::ALL,
        pid::IDENTIFY_DEVICE,
        vec![1],
    );
    // A GET: the request, the timeout, the longest answer, the gap.
    assert_eq!(timing.worst_case_us(&get), 1_332 + 2_800 + 11_496 + 176);
    assert_eq!(
        timing.worst_case_us(&branch),
        timing.packet_us(38) + 5_800 + 176
    );
    assert_eq!(timing.worst_case_us(&broadcast), timing.packet_us(27) + 176);
    assert_eq!(
        (Kind::of(&get), Kind::of(&branch), Kind::of(&broadcast)),
        (Kind::Command, Kind::Branch, Kind::Broadcast)
    );

    let mut c = controller(BudgetMode::Burst);
    let before = c.budget.worst_case_us(&timing, &get);
    c.budget.observe(Kind::Command, 30_000);
    assert_eq!(c.budget.worst_case_us(&timing, &get), 30_000);
    assert_eq!(
        c.budget.worst_case_us(&timing, &branch),
        timing.worst_case_us(&branch),
        "per kind"
    );
    // It is forgotten once enough faster transactions have followed.
    for _ in 0..64 {
        c.budget.observe(Kind::Command, 5_000);
    }
    assert_eq!(c.budget.worst_case_us(&timing, &get), before);
    assert_eq!(c.budget.gap_us(50_000, 22_760), 50_000 - 22_760 - 7_500);
    assert_eq!(c.budget.gap_us(33_333, 0), 33_333 - 5_000);
}

/// Passes requests to a simulated line, lets the test alter each exchange,
/// and keeps what was sent.
struct Scripted<F: FnMut(&Packet, &mut Exchange)> {
    line: SimLine,
    alter: F,
    seen: Vec<Packet>,
}

impl<F: FnMut(&Packet, &mut Exchange)> RdmLine for Scripted<F> {
    fn transact(&mut self, request: &[u8]) -> Exchange {
        let p = Packet::decode(request).unwrap();
        let mut e = self.line.transact(request);
        (self.alter)(&p, &mut e);
        self.seen.push(p);
        e
    }
}

/// Each request carries the next transaction number; a line that turns out
/// slower than the arithmetic is planned for as it is.
#[test]
fn transactions_are_numbered_and_measured() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = Scripted {
        line: SimLine::new(vec![Responder::new(uid, "Spot")]),
        alter: |_: &Packet, e: &mut Exchange| e.took_us = 25_000,
        seen: Vec::new(),
    };
    let mut c = controller(BudgetMode::Burst);
    for i in 0..3 {
        c.submit(Request::get(i, uid, pid::DEVICE_INFO, vec![]));
    }
    // A gap of 42.5 ms: by the arithmetic two would fit; measured, one.
    let first = c.tick(0.0, 50_000, 0, &mut line);
    assert_eq!(
        (first.transactions, first.used_us, first.starved),
        (1, 25_000, true)
    );
    c.tick(0.05, 50_000, 0, &mut line);
    c.tick(0.10, 50_000, 0, &mut line);
    let numbers: Vec<u8> = line.seen.iter().map(|p| p.transaction).collect();
    assert_eq!(numbers, vec![0, 1, 2]);
    assert!(line.seen.iter().all(|p| p.source == c.uid));
    assert_eq!(c.take_completed().len(), 3);
}

/// A device that says it has messages, then has none, answers the drain
/// with an empty status: nothing is delivered. A drain nobody answers is a
/// comms error like any other.
#[test]
fn draining_queued_messages() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = Scripted {
        line: SimLine::new(vec![Responder::new(uid, "Spot")]),
        alter: |p: &Packet, e: &mut Exchange| {
            if p.pid == pid::DEVICE_INFO
                && let Some(mut r) = e.reply.as_deref().and_then(|b| Packet::decode(b).ok())
            {
                r.message_count = 1;
                e.reply = Some(r.encode());
            }
        },
        seen: Vec::new(),
    };
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, uid, pid::DEVICE_INFO, vec![]));
    c.tick(0.0, 1_000_000, 0, &mut line);
    let pids: Vec<u16> = line.seen.iter().map(|p| p.pid).collect();
    assert_eq!(pids, vec![pid::DEVICE_INFO, pid::QUEUED_MESSAGE]);
    assert!(c.take_messages().is_empty());
    assert_eq!(c.health(uid).comms_errors, 0);

    let mut deaf = Scripted {
        line: SimLine::new(vec![Responder::new(uid, "Spot")]),
        alter: |p: &Packet, e: &mut Exchange| {
            if p.pid == pid::QUEUED_MESSAGE {
                e.reply = None;
            } else if let Some(mut r) = e.reply.as_deref().and_then(|b| Packet::decode(b).ok()) {
                r.message_count = 1;
                e.reply = Some(r.encode());
            }
        },
        seen: Vec::new(),
    };
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, uid, pid::DEVICE_INFO, vec![]));
    c.tick(0.0, 1_000_000, 0, &mut deaf);
    assert_eq!(c.health(uid).comms_errors, 1);
}

/// An idle line does not save up a burst: the bucket holds a tick's worth.
#[test]
fn an_idle_budget_does_not_save_up() {
    let uid = RdmUid::new(0x4150, 1);
    let mut line = SimLine::new(vec![Responder::new(uid, "Spot")]);
    let mut c = controller(BudgetMode::Background);
    for k in 0..200 {
        c.tick(f64::from(k) * 0.05, 1_000_000, 0, &mut line);
    }
    for i in 0..50 {
        c.submit(Request::get(i, uid, pid::DEVICE_INFO, vec![]));
    }
    let r = c.tick(10.0, 1_000_000, 0, &mut line);
    assert_eq!(r.transactions, 1);
}

#[test]
fn a_simulated_line_takes_as_long_as_the_bytes() {
    let uid = RdmUid::new(0x4150, 1);
    let t = RdmTiming::default();
    let mut line = SimLine::new(vec![Responder::new(uid, "Spot")]);
    let get = Packet::request(CommandClass::Get, uid, pid::DEVICE_INFO, vec![]).encode();
    let e = line.transact(&get);
    assert_eq!(e.reply.as_ref().unwrap().len(), 45);
    assert_eq!(e.took_us, t.packet_us(26) + 176 + t.packet_us(45) + 176);
    let nobody = Packet::request(
        CommandClass::Get,
        RdmUid::new(1, 1),
        pid::DEVICE_INFO,
        vec![],
    )
    .encode();
    assert_eq!(
        line.transact(&nobody).took_us,
        t.packet_us(26) + 2_800 + 176
    );
    // A GET that happens to carry the branch's parameter number is still a
    // command, timed as one.
    let odd = Packet::request(CommandClass::Get, uid, pid::DISC_UNIQUE_BRANCH, vec![]);
    assert_eq!(Kind::of(&odd), Kind::Command);
}

/// A line whose devices answer as a function says.
struct Answers<F: FnMut(&Packet) -> Packet>(F);

impl<F: FnMut(&Packet) -> Packet> RdmLine for Answers<F> {
    fn transact(&mut self, request: &[u8]) -> Exchange {
        let reply = (self.0)(&Packet::decode(request).unwrap());
        Exchange {
            reply: Some(reply.encode()),
            took_us: 1_000,
        }
    }
}

/// A device whose answer never ends is given up on, and does not keep the
/// line from the others.
#[test]
fn an_answer_that_never_ends_is_given_up() {
    let (bad, good) = (RdmUid::new(0x4150, 1), RdmUid::new(0x4150, 2));
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, bad, pid::DEVICE_LABEL, vec![]));
    c.submit(Request::get(2, good, pid::DEVICE_LABEL, vec![]));
    let mut asked = 0;
    let mut line = Answers(|r: &Packet| {
        if r.destination == good {
            return r.reply(good, ResponseType::Ack, b"Good".to_vec());
        }
        asked += 1;
        r.reply(bad, ResponseType::AckOverflow, vec![b'x'; 200])
    });
    for t in 0..10 {
        c.tick(f64::from(t), 1_000_000, 0, &mut line);
    }
    let done = c.take_completed();
    assert_eq!(done.len(), 2, "both finished");
    assert_eq!(done[0].outcome, Outcome::Corrupt);
    assert_eq!(done[1].outcome, Outcome::Ack(b"Good".to_vec()));
    assert_eq!(asked, 16);
}

/// A device that asks for more time is asked again within seconds whatever
/// it says, and not for ever.
#[test]
fn a_wait_is_capped_and_so_is_their_number() {
    let uid = RdmUid::new(0x4150, 1);
    // It says 6 553 seconds, and is ready after two.
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, uid, pid::DEVICE_LABEL, vec![]));
    let mut asked = 0;
    let mut line = Answers(|r: &Packet| {
        asked += 1;
        if asked == 1 {
            r.reply(uid, ResponseType::AckTimer, vec![0xFF, 0xFF])
        } else {
            r.reply(uid, ResponseType::Ack, b"Slow".to_vec())
        }
    });
    c.tick(0.0, 1_000_000, 0, &mut line);
    c.tick(4.9, 1_000_000, 0, &mut line);
    assert_eq!(c.pending(), 1, "it is given five seconds");
    c.tick(5.0, 1_000_000, 0, &mut line);
    assert_eq!(
        c.take_completed()[0].outcome,
        Outcome::Ack(b"Slow".to_vec())
    );

    // One that only ever asks for more time.
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, uid, pid::DEVICE_LABEL, vec![]));
    let mut line = Answers(|r: &Packet| r.reply(uid, ResponseType::AckTimer, vec![0, 1]));
    for t in 0..60 {
        c.tick(f64::from(t), 1_000_000, 0, &mut line);
    }
    assert_eq!(c.take_completed()[0].outcome, Outcome::Corrupt);
    assert_eq!(c.pending(), 0);
}

/// A queued message is an answer to something asked before, so it may answer
/// a SET, and be about a sub-device. Everything else about it is checked.
#[test]
fn queued_messages_may_answer_a_set_or_a_sub_device() {
    let uid = RdmUid::new(0x4150, 1);
    let queued = |change: fn(&mut Packet)| {
        let mut c = controller(BudgetMode::Burst);
        c.submit(Request::get(1, uid, pid::DEVICE_LABEL, vec![]));
        let mut line = Answers(|r: &Packet| {
            let mut p = r.reply(uid, ResponseType::Ack, vec![]);
            if r.pid == pid::QUEUED_MESSAGE {
                p.pid = pid::DMX_START_ADDRESS;
                change(&mut p);
            } else {
                p.message_count = 1;
            }
            p
        });
        c.tick(0.0, 1_000_000, 0, &mut line);
        (c.take_messages(), c.health(uid).comms_errors)
    };
    let (messages, errors) = queued(|p| p.command_class = CommandClass::SetResponse);
    assert_eq!((messages.len(), errors), (1, 0), "answers a SET");
    assert_eq!(messages[0].1.command_class, CommandClass::SetResponse);
    let (messages, errors) = queued(|p| p.sub_device = 3);
    assert_eq!((messages.len(), errors), (1, 0), "about a sub-device");
    assert_eq!(messages[0].1.sub_device, 3);
    for lie in [
        (|p| p.source = RdmUid::new(0x4150, 2)) as fn(&mut Packet),
        |p| p.destination = RdmUid::new(0x7FF0, 2),
        |p| p.transaction ^= 1,
        |p| p.command_class = CommandClass::Get,
    ] {
        let (messages, errors) = queued(lie);
        assert_eq!((messages.len(), errors), (0, 1));
    }
}

/// A SET to every sub-device is answered by the device, which may name the
/// root or a sub-device rather than "all".
#[test]
fn a_set_to_all_sub_devices_is_answered_by_any() {
    let uid = RdmUid::new(0x4150, 1);
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request {
        sub_device: ALL_SUB_DEVICES,
        ..Request::set(1, uid, pid::IDENTIFY_DEVICE, vec![1])
    });
    let mut line = Answers(|r: &Packet| {
        let mut p = r.reply(uid, ResponseType::Ack, vec![]);
        p.sub_device = 0;
        p
    });
    c.tick(0.0, 1_000_000, 0, &mut line);
    assert_eq!(c.take_completed()[0].outcome, Outcome::Ack(vec![]));
}

/// Two devices, one of which always has one more message: it gets its turn,
/// and the other's requests and discovery go on.
#[test]
fn a_device_with_endless_messages_does_not_hold_the_line() {
    let (bad, good) = (RdmUid::new(0x4150, 1), RdmUid::new(0x4150, 2));
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(0, bad, pid::DEVICE_LABEL, vec![]));
    for tag in 1..=5 {
        c.submit(Request::get(tag, good, pid::DEVICE_LABEL, vec![]));
    }
    c.discovery.full();
    let mut order = Vec::new();
    let mut line = Answers(|r: &Packet| {
        order.push((r.destination, r.pid));
        let mut p = r.reply(r.destination, ResponseType::Ack, vec![]);
        if r.destination == bad {
            p.message_count = 1;
            if r.pid == pid::QUEUED_MESSAGE {
                p.pid = pid::LAMP_STATE;
            }
        }
        p
    });
    c.tick(0.0, 1_000_000, 0, &mut line);
    let queued = (bad, pid::QUEUED_MESSAGE);
    assert_eq!(order[0], (bad, pid::DEVICE_LABEL));
    assert!(order[1..17].iter().all(|x| *x == queued), "sixteen");
    assert_eq!(order[17..22], [(good, pid::DEVICE_LABEL); 5]);
    assert_eq!(c.take_completed().len(), 6);
    // Then discovery, and only then its next turn.
    let next = order[22..].iter().position(|x| *x == queued).unwrap();
    assert!(next >= 16, "discovery ran for {next}");
    assert!(order[22 + next..][..16].iter().all(|x| *x == queued));
    assert_ne!(order[22 + next + 16], queued, "and stops again");
}

/// A device that really has more than one turn's messages gives them all, in
/// order, with the others' requests let in between.
#[test]
fn more_messages_than_a_turn_are_all_fetched() {
    let (busy, other) = (RdmUid::new(0x4150, 1), RdmUid::new(0x4150, 2));
    let mut full = Responder::new(busy, "Busy");
    for n in 0..40 {
        full.queued.push_back((pid::DMX_START_ADDRESS, vec![0, n]));
    }
    let mut line = SimLine::new(vec![full, Responder::new(other, "Other")]);
    let mut c = controller(BudgetMode::Burst);
    c.submit(Request::get(1, busy, pid::DEVICE_INFO, vec![]));
    c.submit(Request::get(2, other, pid::DEVICE_INFO, vec![]));
    c.submit(Request::get(3, busy, pid::DEVICE_LABEL, vec![]));
    c.submit(Request::get(4, other, pid::DEVICE_LABEL, vec![]));
    let mut sent = Vec::new();
    for t in 0..5 {
        let mut spy = Spy(&mut line, &mut sent);
        c.tick(f64::from(t), 1_000_000, 0, &mut spy);
    }
    let q = pid::QUEUED_MESSAGE;
    let runs: Vec<(u16, usize)> = sent
        .chunk_by(|a, b| a == b)
        .map(|r| (r[0], r.len()))
        .collect();
    assert_eq!(
        runs,
        [
            (pid::DEVICE_INFO, 1),
            (q, 16),
            (pid::DEVICE_INFO, 1),
            (pid::DEVICE_LABEL, 2),
            (q, 24),
        ]
    );
    let got: Vec<u8> = c.take_messages().iter().map(|(_, p)| p.data[1]).collect();
    assert_eq!(got, (0..40).collect::<Vec<_>>(), "every one, in order");
    assert_eq!(c.take_completed().len(), 4);
}

/// Work that never lets up does not keep the rest of the messages waiting
/// for ever: they go after what was already waiting.
#[test]
fn the_rest_is_fetched_however_busy_the_line_is() {
    let (busy, other) = (RdmUid::new(0x4150, 1), RdmUid::new(0x4150, 2));
    let mut full = Responder::new(busy, "Busy");
    for n in 0..20 {
        full.queued.push_back((pid::DMX_START_ADDRESS, vec![0, n]));
    }
    let mut line = SimLine::new(vec![full, Responder::new(other, "Other")]);
    let mut c = controller(BudgetMode::Active);
    c.submit(Request::get(0, busy, pid::DEVICE_INFO, vec![]));
    let mut messages = 0;
    for t in 0..60 {
        // More than a tenth of a second at a hundred a second can carry.
        for _ in 0..12 {
            c.submit(Request::get(1, other, pid::DEVICE_INFO, vec![]));
        }
        c.tick(f64::from(t) * 0.1, 1_000_000, 0, &mut line);
        messages += c.take_messages().len();
    }
    assert!(c.pending() > 50, "the line never caught up");
    assert_eq!(messages, 20);
}

/// A simulated line that loses or garbles the replies it is told to, counted
/// from the first exchange, and keeps what was asked.
struct Lossy {
    line: SimLine,
    lose: fn(usize) -> bool,
    garble: bool,
    asked: Vec<(CommandClass, u16)>,
}

impl RdmLine for Lossy {
    fn transact(&mut self, request: &[u8]) -> Exchange {
        let p = Packet::decode(request).unwrap();
        self.asked.push((p.command_class, p.pid));
        let mut e = self.line.transact(request);
        if (self.lose)(self.asked.len()) {
            e.reply = e.reply.filter(|_| self.garble).map(|mut b| {
                b[20] ^= 0xFF;
                b
            });
        }
        e
    }
}

/// One request to `device` over such a line: how it ended, the failures
/// counted, and what was asked.
fn over_lossy(
    device: Responder,
    request: Request,
    garble: bool,
    lose: fn(usize) -> bool,
) -> (Outcome, u32, Vec<(CommandClass, u16)>) {
    let uid = device.uid;
    let mut c = controller(BudgetMode::Burst);
    c.submit(request);
    let mut line = Lossy {
        line: SimLine::new(vec![device]),
        lose,
        garble,
        asked: Vec::new(),
    };
    for t in 0..3 {
        c.tick(f64::from(t), 1_000_000, 0, &mut line);
    }
    let done = c.take_completed();
    assert_eq!((done.len(), c.pending()), (1, 0));
    (
        done[0].outcome.clone(),
        c.health(uid).comms_errors,
        line.asked,
    )
}

/// A reply lost or garbled once or twice is asked for again, and what comes
/// back is the answer. Three in a row is one failure.
#[test]
fn a_lost_reply_is_asked_for_again() {
    let uid = RdmUid::new(0x4150, 1);
    let ask = || Request::get(1, uid, pid::DEVICE_MODEL_DESCRIPTION, vec![]);
    for garble in [false, true] {
        for lose in [(|n| n == 1) as fn(usize) -> bool, |n| n <= 2] {
            let got = over_lossy(Responder::new(uid, "Spot"), ask(), garble, lose);
            assert_eq!(got.0, Outcome::Ack(b"Spot".to_vec()));
            assert_eq!(got.1, 0, "nothing failed");
        }
        let got = over_lossy(Responder::new(uid, "Spot"), ask(), garble, |_| true);
        let gave_up = if garble {
            Outcome::Corrupt
        } else {
            Outcome::Timeout
        };
        assert_eq!((got.0, got.1, got.2.len()), (gave_up, 1, 3));
    }
}

/// A long answer that loses a piece, whichever it is, comes back whole or
/// not at all: never with a hole that nobody notices. The first is the one
/// that hides, since nothing yet says the answer is long.
#[test]
fn a_long_answer_with_a_lost_piece_comes_back_whole() {
    let uid = RdmUid::new(0x4150, 1);
    let long: Vec<u8> = (0..600_u32)
        .map(|i| u8::try_from(i * 7 % 251).unwrap())
        .collect();
    let device = || {
        let mut r = Responder::new(uid, "Spot");
        r.values.insert(0x8001, long.clone());
        r
    };
    let ask = || Request::get(1, uid, 0x8001, vec![]);
    for garble in [false, true] {
        for lose in [
            (|n| n == 1) as fn(usize) -> bool,
            |n| n == 2,
            |n| n == 3,
            |n| n == 1 || n == 2,
            |n| n == 1 || n == 4,
            |n| n == 3 || n == 5,
        ] {
            let got = over_lossy(device(), ask(), garble, lose);
            assert_eq!((got.0, got.1), (Outcome::Ack(long.clone()), 0));
        }
    }
}

/// Setting a value twice sets it once. Doing something twice does it twice:
/// a reset, or a manufacturer's own parameter, is sent once whatever
/// happens to its reply.
#[test]
fn only_settings_are_set_again() {
    let uid = RdmUid::new(0x4150, 1);
    for (pid, data, sent) in [
        (pid::IDENTIFY_DEVICE, vec![1], 3),
        (pid::DMX_START_ADDRESS, vec![0, 9], 3),
        (pid::DEVICE_LABEL, b"Left".to_vec(), 3),
        (pid::DMX_PERSONALITY, vec![1], 3),
        (pid::RESET_DEVICE, vec![1], 1),
        (pid::LAMP_STATE, vec![1], 1),
        (0x8001, vec![1], 1),
    ] {
        let set = Request::set(1, uid, pid, data);
        let got = over_lossy(Responder::new(uid, "Spot"), set, false, |_| true);
        assert_eq!(got.0, Outcome::Timeout);
        assert_eq!(got.2, vec![(CommandClass::Set, pid); sent]);
    }
}

/// A device already absent gets one try, so it does not take three times
/// the line time of one that is there.
#[test]
fn an_absent_device_is_tried_once() {
    let uid = RdmUid::new(0x4150, 1);
    let mut c = controller(BudgetMode::Burst);
    let mut line = SimLine::new(vec![Responder::new(uid, "Spot")]);
    line.responder(uid).unwrap().present = false;
    let mut spent = Vec::new();
    for t in 0..5 {
        c.submit(Request::get(1, uid, pid::DEVICE_INFO, vec![]));
        spent.push(c.tick(f64::from(t), 1_000_000, 0, &mut line).transactions);
    }
    assert_eq!(spent, [3, 3, 3, 1, 1]);
    assert_eq!(c.health(uid).comms_errors, 5);
}

/// Queued and status messages are handed over once, so asking again would
/// get the next ones and hide the loss. The first request here is repeated;
/// the collecting is not.
#[test]
fn message_collection_is_never_repeated() {
    let uid = RdmUid::new(0x4150, 1);
    let mut device = Responder::new(uid, "Spot");
    device.queued.push_back((pid::LAMP_STATE, vec![2]));
    let info = Request::get(1, uid, pid::DEVICE_INFO, vec![]);
    let (outcome, errors, asked) = over_lossy(device, info, false, |n| n == 2);
    assert!(matches!(outcome, Outcome::Ack(_)));
    assert_eq!(errors, 1);
    let queued = (CommandClass::Get, pid::QUEUED_MESSAGE);
    assert_eq!(asked.iter().filter(|a| **a == queued).count(), 1);
    for pid in [pid::QUEUED_MESSAGE, pid::STATUS_MESSAGES] {
        let get = Request::get(1, uid, pid, vec![2]);
        let got = over_lossy(Responder::new(uid, "Spot"), get, false, |_| true);
        assert_eq!((got.0, got.2.len()), (Outcome::Timeout, 1));
    }
}
