use std::io::{ErrorKind, Read};

use super::{ReadCounter, ReadEvent, read_terminal};
use crate::history::{OutputHistory, ReadMark, ReadPrivacy};
use crate::pty::{OutputReader, Room};

struct Script {
    history: OutputHistory,
    steps: std::vec::IntoIter<Step>,
    continuing: bool,
}

enum Step {
    Wait(bool),
    Part(&'static [u8]),
    Last(&'static [u8]),
    End,
    Gone,
}

impl OutputReader for Script {
    fn continues_read(&self) -> bool {
        self.continuing
    }
}

impl Read for Script {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let step = self.steps.next().expect("unexpected extra read");
        self.continuing = matches!(step, Step::Wait(true) | Step::Part(_));
        match step {
            Step::Wait(_) => Err(ErrorKind::WouldBlock.into()),
            Step::End => Ok(0),
            Step::Gone => Err(ErrorKind::BrokenPipe.into()),
            Step::Part(bytes) | Step::Last(bytes) => {
                out[..bytes.len()].copy_from_slice(bytes);
                if self.continuing {
                    self.history.resume_retaining();
                }
                Ok(bytes.len())
            }
        }
    }
}

fn collect(
    reader: impl OutputReader,
    privacy: &ReadPrivacy,
    wait: impl FnMut() -> Room,
) -> Vec<(Vec<u8>, ReadMark)> {
    let counter = ReadCounter {
        read: Default::default(),
        #[cfg(feature = "testing")]
        pauses: Default::default(),
    };
    let (sender, mut receiver) = tokio::sync::mpsc::channel(16);
    read_terminal(reader, &mut [0; 4], privacy, &counter, &sender, wait);
    drop(sender);
    let mut batches = Vec::new();
    for _ in 0..16 {
        match receiver.try_recv().expect("missing terminal event") {
            ReadEvent::Bytes(bytes, mark) => {
                assert!(!bytes.is_empty());
                batches.push((bytes, mark));
            }
            ReadEvent::Ended => {
                assert!(receiver.try_recv().is_err(), "event after end");
                let size: u128 = batches.iter().map(|(bytes, _)| bytes.len() as u128).sum();
                assert_eq!(*counter.read.lock().unwrap(), size);
                return batches;
            }
        }
    }
    panic!("missing end");
}

fn script(steps: Vec<Step>, history: OutputHistory) -> Script {
    Script {
        history,
        steps: steps.into_iter(),
        continuing: false,
    }
}

fn waiting(private: bool, cycle: bool, pending: bool) {
    let mut history = OutputHistory::in_memory(32);
    if private {
        history.stop_retaining();
    }
    let privacy = history.read_privacy().clone();
    let first = privacy.mark();
    let reader = script(
        vec![
            Step::Wait(pending),
            Step::Wait(pending),
            Step::Last(b"x"),
            Step::Last(b"y"),
            Step::End,
        ],
        OutputHistory::in_memory(32),
    );
    let mut waits = 0;
    let batches = collect(reader, &privacy, || {
        waits += 1;
        match waits {
            1 => {
                if cycle {
                    history.stop_retaining();
                }
                Room::NotYet
            }
            2 => {
                if private || cycle {
                    history.resume_retaining();
                }
                Room::Ready
            }
            _ => panic!("unexpected wait"),
        }
    });
    assert_eq!(waits, 2);
    let next = privacy.mark();
    if pending && (private || cycle) {
        assert_ne!(first, next);
        assert_eq!(
            batches,
            [(b"x".to_vec(), first), (b"y".to_vec(), next)],
            "pending read was relabelled"
        );
    } else {
        assert_eq!(
            batches,
            [(b"xy".to_vec(), next)],
            "a new read kept an old mark"
        );
    }
}

#[test]
fn a_pending_read_keeps_its_mark_through_repeated_waits() {
    waiting(true, false, true);
}

#[test]
fn an_outstanding_read_cannot_cross_a_full_privacy_cycle() {
    waiting(false, true, true);
}

#[test]
fn a_read_with_no_outstanding_operation_samples_again_after_waiting() {
    waiting(true, false, false);
}

#[test]
fn consecutive_reads_in_one_epoch_stay_together() {
    waiting(false, false, true);
}

#[test]
fn a_buffered_tail_keeps_the_mark_of_the_read_that_filled_it() {
    let mut history = OutputHistory::in_memory(32);
    history.stop_retaining();
    let privacy = history.read_privacy().clone();
    let private = privacy.mark();
    let reader = script(
        vec![
            Step::Last(b"a"),
            Step::Part(b"bcd"),
            Step::Part(b"efgh"),
            Step::Last(b"ij"),
            Step::Last(b"k"),
            Step::Gone,
        ],
        history,
    );
    let batches = collect(reader, &privacy, || panic!("immediate reads never wait"));
    let public = privacy.mark();
    assert_ne!(private, public);
    assert_eq!(
        batches,
        [
            (b"abcd".to_vec(), private),
            (b"efgh".to_vec(), private),
            (b"ij".to_vec(), private),
            (b"k".to_vec(), public),
        ],
        "buffered tail was relabelled"
    );
}

#[cfg(windows)]
#[test]
fn a_console_pipe_read_stays_private_until_its_last_byte() {
    use std::io::Write;
    use std::time::Duration;

    let (reader, waiter, mut writer) = crate::windows::conpty::output_pipe();
    let mut history = OutputHistory::in_memory(32);
    history.stop_retaining();
    let privacy = history.read_privacy().clone();
    let first = privacy.mark();
    let mut waits = 0;
    let batches = collect(reader, &privacy, || {
        waits += 1;
        match waits {
            1 => Room::NotYet,
            2 => {
                writer.write_all(b"abcdefghij").expect("console output");
                assert_eq!(waiter.wait(Duration::from_secs(5)), Room::Ready);
                history.resume_retaining();
                Room::Ready
            }
            3 => {
                writer.write_all(b"k").expect("later output");
                assert_eq!(waiter.wait(Duration::from_secs(5)), Room::Ready);
                Room::Ready
            }
            4 => Room::Gone,
            _ => panic!("unexpected wait"),
        }
    });
    assert_eq!(waits, 4);
    let public = privacy.mark();
    assert_ne!(first, public);
    assert_eq!(
        batches,
        [
            (b"abcd".to_vec(), first),
            (b"efgh".to_vec(), first),
            (b"ij".to_vec(), first),
            (b"k".to_vec(), public),
        ]
    );
}
