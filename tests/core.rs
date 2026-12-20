use std::io;
use std::time::UNIX_EPOCH;

use rigelcut::device::{DevCmd, DevEvent, PolledWorker, Simulator, Transport};
use rigelcut::joblog::{self, JobStart};
use rigelcut::materials::{MaterialStore, Preset};
use rigelcut::model::{Project, Settings};

#[test]
fn simulator_read_returns_zero_when_no_reply_is_pending() {
    let mut simulator = Simulator::new();
    let mut buf = [0; 128];
    let n = simulator.read(&mut buf).unwrap();
    assert!(buf[..n].starts_with(b"Grbl"));
    assert_eq!(simulator.read(&mut buf).unwrap(), 0);
}

#[test]
fn injected_transport_streams_through_the_grbl_worker() {
    struct PlatformTransport(Option<&'static [u8]>);

    impl Transport for PlatformTransport {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let bytes = self.0.take().ok_or(io::ErrorKind::WouldBlock)?;
            buf[..bytes.len()].copy_from_slice(bytes);
            Ok(bytes.len())
        }

        fn write_all(&mut self, data: &[u8]) -> io::Result<()> {
            if data == b"G90\n" {
                self.0 = Some(b"ok\n<Idle|MPos:0,0,0>\n");
            } else {
                assert_eq!(data, b"?");
            }
            Ok(())
        }
    }

    let (mut worker, commands, events) = PolledWorker::new();
    commands.send(DevCmd::ConnectTransport {
        name: "platform adapter".into(),
        transport: Box::new(PlatformTransport(Some(b"Grbl 1.1h\n"))),
    }).unwrap();
    worker.poll();
    assert!(events.try_iter().any(|e| matches!(e, DevEvent::Connected(_))));

    commands.send(DevCmd::StartJob { name: "sample".into(), lines: vec!["G90".into()] }).unwrap();
    worker.poll();
    worker.poll();
    let received: Vec<_> = events.try_iter().collect();
    assert!(received.iter().any(|e| matches!(e, DevEvent::Progress { done: 1, total: 1 })));
    assert!(received.iter().any(|e| matches!(e, DevEvent::JobFinished { ok: true, .. })));
}

#[test]
fn persistence_uses_the_callers_directory() {
    let dir = std::env::temp_dir().join(format!("fluidfire-core-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let custom = dir.join("custom");
    let other = dir.join("other");

    let settings = Settings { bed_width: 123.0, ..Settings::default() };
    settings.save_in(&custom).unwrap();
    assert_eq!(Settings::load_in(&custom).bed_width, 123.0);
    assert_eq!(Settings::load_in(&other).bed_width, Settings::default().bed_width);

    let (mut store, warning) = MaterialStore::load_in(&custom);
    assert!(warning.is_none());
    store.presets.push(Preset { name: "paper".into(), ..Preset::default() });
    store.save().unwrap();
    assert_eq!(MaterialStore::load_in(&custom).0.presets, store.presets);
    assert!(MaterialStore::load_in(&other).0.presets.is_empty());

    let record = JobStart::new(&Project::default(), "test".into(), "Simulator", 1.0)
        .finish(UNIX_EPOCH, "completed".into());
    joblog::append(&joblog::path_in(&custom), &record).unwrap();
    assert_eq!(joblog::read_all(&joblog::path_in(&custom)).unwrap(), [record]);
    assert!(joblog::read_all(&joblog::path_in(&other)).unwrap().is_empty());
    assert!(custom.join("settings.json").is_file());
    assert!(custom.join("materials.json").is_file());
    assert!(custom.join("jobs.jsonl").is_file());
    assert!(!other.exists());
    std::fs::remove_dir_all(dir).unwrap();
}
