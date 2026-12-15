use super::*;
use crate::fetch::tests::{Script, ok};
use crate::gather::tests::{region, spec};
use crate::session::tests::{session, temp_dir};
use std::sync::Condvar;
use std::time::Duration;

fn county(snapshot: Arc<OnceLock<Boundaries>>) -> GatherStep {
    GatherStep::new("tiger-county", "County", move |s, _| {
        snapshot
            .set(Boundaries {
                layer: TigerLayer::County,
                year: 2025,
                coordinates: TIGER_COORDINATES.into(),
                prj: String::new(),
                features: vec![],
            })
            .unwrap();
        s.ensure_files(&[spec("tiger-county", "tiger-county")])?;
        Ok(())
    })
}

/// The caller releases the three requests separately. A serial implementation
/// or a callback delayed until after the join must fail within a bounded time.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    waiter: Condvar,
}
impl Gate {
    fn wait(&self) {
        let (open, _) = self
            .waiter
            .wait_timeout_while(self.open.lock().unwrap(), Duration::from_secs(5), |v| !*v)
            .unwrap();
        assert!(
            *open,
            "expected three concurrent starts and a live callback"
        );
    }
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.waiter.notify_all();
    }
}

const IDS: [&str; 3] = ["tiger-tract", "schools-public", "osm"];

#[test]
fn concurrent_fetch_streams_status_then_reassembles_order_and_stats() {
    let root = temp_dir("concurrent-data");
    let body = vec![b'A'; 300_000];
    let script = Script::new((0..4).map(|_| ok(200, vec![], &body)).collect());
    let mut s = session(&script, &root, NetworkMode::Online);
    s.set_api_key(Some(crate::ApiKey::new("testvalue123").unwrap()));
    let snapshot = Arc::new(OnceLock::new());
    let gates: [Arc<Gate>; 3] = Default::default();
    let mut steps = vec![county(snapshot.clone())];
    for (slot, id) in IDS.into_iter().enumerate() {
        let gate = gates[slot].clone();
        let loaded = snapshot.clone();
        steps.push(GatherStep::new(id, id, move |s, _| {
            assert!(loaded.get().is_some());
            assert_eq!(s.has_api_key(), slot == 0);
            gate.wait();
            s.ensure_files(&[spec(id, id)])?;
            Ok(())
        }));
    }
    let events = Arc::new(Mutex::new(Vec::new()));
    let captured = events.clone();
    s.set_progress(Some(Box::new(move |p| {
        captured
            .lock()
            .unwrap()
            .push((p.slot, p.label.to_string(), p.bytes_done, p.bytes_total));
    })));
    let caller = thread::current().id();
    let mut started = BTreeSet::new();
    let mut ended = vec![];
    let report = fetch_configured(&mut s, &steps, &region(), &snapshot, &mut |i, rep| {
        assert_eq!(thread::current().id(), caller);
        if let Some(rep) = rep {
            assert!(started.contains(&i));
            assert_eq!(steps[i].id, rep.id);
            ended.push(i);
            if i >= 2 {
                gates[i - 2].release();
            }
        } else {
            assert!(started.insert(i));
            if started.len() == 4 {
                gates[2].release();
            }
        }
    });
    assert_eq!(ended, [0, 3, 2, 1]);
    assert_eq!(
        report
            .steps
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["tiger-county", "tiger-tract", "schools-public", "osm"]
    );
    assert!(report.steps.iter().all(|r| r.state == StepState::Ready));
    assert_eq!(
        report
            .ledger
            .records
            .iter()
            .map(|r| r.dataset_id.as_str())
            .collect::<Vec<_>>(),
        ["osm", "schools-public", "tiger-county", "tiger-tract"]
    );
    assert!(s.ledger().records.is_empty());
    assert_eq!(s.stats().requests, 4);
    assert_eq!(s.stats().files_downloaded, 4);
    assert_eq!(s.stats().bytes_received, 1_200_000);
    let progress = events.lock().unwrap();
    for (slot, id) in IDS.into_iter().enumerate() {
        assert!(
            progress
                .iter()
                .any(|(n, label, _, total)| *n == slot && label == id && total.is_none())
        );
        assert!(progress.contains(&(slot, id.into(), 300_000, Some(300_000))));
    }
    assert_eq!(script.requests().len(), 4);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn one_stop_reaches_all_workers_and_prevents_any_queued_request() {
    let root = temp_dir("stop-every-source");
    let script = Script::new(vec![ok(200, vec![], b"county")]);
    let mut s = session(&script, &root, NetworkMode::Online);
    let flag = s.cancel_flag();
    let snapshot = Arc::new(OnceLock::new());
    let mut steps = vec![county(snapshot.clone())];
    let gate = Arc::new(Gate::default());
    for id in IDS {
        let pause = gate.clone();
        steps.push(GatherStep::new(id, id, move |s, _| {
            pause.wait();
            assert!(s.cancel_flag().is_cancelled());
            Ok(())
        }));
    }
    for id in ["acs", "colleges", "gtfs"] {
        steps.push(GatherStep::new(id, id, |_, _| {
            panic!("started after cancel")
        }));
    }
    let mut started = BTreeSet::new();
    let mut finished = BTreeSet::new();
    let stopped = Arc::new(Mutex::new(BTreeSet::new()));
    let removed = stopped.clone();
    s.set_progress(Some(Box::new(move |p| {
        if p.bytes_total == Some(0) {
            removed.lock().unwrap().insert(p.slot);
        }
    })));
    let report = fetch_configured(&mut s, &steps, &region(), &snapshot, &mut |i, rep| {
        if rep.is_some() {
            assert!(finished.insert(i));
        } else {
            assert!(started.insert(i));
            if started.len() == 4 {
                flag.cancel();
                gate.release();
            }
        }
    });
    assert_eq!(started, (0..4).collect());
    assert_eq!(finished, (0..7).collect());
    assert_eq!(report.steps[0].state, StepState::Ready);
    assert!(
        report.steps[1..]
            .iter()
            .all(|r| r.state == StepState::Cancelled)
    );
    assert_eq!(*stopped.lock().unwrap(), (0..3).collect());
    assert_eq!(s.stats().requests, 1);
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn missing_boundary_keeps_network_reads_serial_and_other_sources_can_finish() {
    let root = temp_dir("no-county-snapshot");
    let script = Script::new(vec![]);
    let mut s = session(&script, &root, NetworkMode::Online);
    let serial = Arc::new(Mutex::new(Vec::new()));
    let mut steps = vec![GatherStep::new("tiger-county", "County", |_, _| {
        Err(DataError::parse("county", "unreadable"))
    })];
    for id in ["tiger-tract", "schools-public", "osm", "gtfs", "acs"] {
        let calls = serial.clone();
        steps.push(GatherStep::new(id, id, move |_, _| {
            calls.lock().unwrap().push((id, thread::current().id()));
            Ok(())
        }));
    }
    let report = fetch_configured(&mut s, &steps, &region(), &OnceLock::new(), &mut |_, _| {});
    assert_eq!(report.steps[0].state, StepState::Failed);
    assert!(
        report.steps[1..]
            .iter()
            .all(|r| r.state == StepState::Ready)
    );
    let calls = serial.lock().unwrap();
    let schools = calls.iter().find(|v| v.0 == "schools-public").unwrap().1;
    let main = calls.iter().find(|v| v.0 == "tiger-tract").unwrap().1;
    assert_ne!(main, schools);
    assert_eq!(
        calls
            .iter()
            .filter(|v| v.1 == main)
            .map(|v| v.0)
            .collect::<Vec<_>>(),
        ["tiger-tract", "osm", "gtfs", "acs"]
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn offline_model_fetch_uses_the_serial_list_and_respects_the_agreement() {
    let root = temp_dir("offline-source-order");
    let script = Script::new(vec![]);
    let mut s = session(&script, &root, NetworkMode::Offline);
    for accepted in [false, true] {
        let options = GatherOptions {
            accept_nces_data_usage_agreement: accepted,
        };
        let list = model_input_steps_with(&options);
        let mut next = 0;
        let report = fetch_model(&mut s, &options, &region(), &mut |i, rep| {
            assert_eq!(i, next);
            if rep.is_some() {
                next += 1;
            }
        });
        assert!(report.offline);
        assert_eq!(next, list.len());
        assert_eq!(
            report.steps.iter().any(|r| r.id == "schools-private"),
            accepted
        );
        assert_eq!(
            report.steps.iter().map(|r| &r.id).collect::<Vec<_>>(),
            list.iter().map(|r| &r.id).collect::<Vec<_>>()
        );
        assert_eq!(s.stats().requests, 0);
    }
    std::fs::remove_dir_all(root).unwrap();
}
