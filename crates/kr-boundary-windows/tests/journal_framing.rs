//! The journal's record framing against real bytes: the checksum's published vectors, the exact
//! bytes of a record, a record cut at every offset, and each kind of damage.

use kr_boundary_windows::journal::framing::{FramingError, MAX_RECORD, crc32c, encode, read_all};

fn journal(payloads: &[&[u8]]) -> Vec<u8> {
    payloads
        .iter()
        .flat_map(|payload| encode(payload).unwrap())
        .collect()
}

#[test]
fn the_checksum_is_crc_32c() {
    // The Castagnoli check value and the vectors of RFC 3720, appendix B.4.
    assert_eq!(crc32c(b"123456789"), 0xE306_9283);
    assert_eq!(crc32c(&[0_u8; 32]), 0x8A91_36AA);
    assert_eq!(crc32c(&[0xFF_u8; 32]), 0x62A8_AB43);
    let ascending: Vec<u8> = (0..32).collect();
    assert_eq!(crc32c(&ascending), 0x46DD_794E);
    assert_eq!(crc32c(b""), 0);
}

#[test]
fn a_record_is_its_length_its_bytes_and_a_checksum_of_both() {
    // The length is little-endian, and the checksum covers the length, so these eight bytes are
    // what any writer must produce for the two bytes "ok".
    let record = encode(b"ok").unwrap();
    assert_eq!(&record[..6], [2, 0, 0, 0, b'o', b'k']);
    let expected = crc32c(&[2, 0, 0, 0, b'o', b'k']);
    assert_eq!(&record[6..], expected.to_le_bytes());
    assert_eq!(record.len(), 10);
}

#[test]
fn records_come_back_in_order_with_nothing_dropped() {
    let bytes = journal(&[b"begin", b"", b"a longer row with \0 and \n inside", b"end"]);
    let reading = read_all(&bytes);
    assert_eq!(reading.damage, None);
    assert_eq!(
        reading.records,
        [
            b"begin".as_slice(),
            b"".as_slice(),
            b"a longer row with \0 and \n inside".as_slice(),
            b"end".as_slice()
        ]
    );
    assert_eq!(reading.valid_len, bytes.len());
    assert_eq!(reading.torn_len(bytes.len()), 0);
    assert!(read_all(b"").records.is_empty());
}

#[test]
fn a_last_record_cut_at_any_offset_is_dropped_and_the_earlier_ones_stay() {
    let first = journal(&[b"begin", b"middle"]);
    let last = encode(b"the row a crash cut").unwrap();
    for cut in 0..last.len() {
        let mut bytes = first.clone();
        bytes.extend_from_slice(&last[..cut]);
        let reading = read_all(&bytes);
        assert_eq!(reading.damage, None, "cut {cut}");
        assert_eq!(reading.records, [b"begin".as_slice(), b"middle".as_slice()]);
        assert_eq!(reading.valid_len, first.len(), "cut {cut}");
        assert_eq!(reading.torn_len(bytes.len()), cut);
    }
    let mut whole = first.clone();
    whole.extend_from_slice(&last);
    assert_eq!(read_all(&whole).records.len(), 3);
}

#[test]
fn a_last_record_with_a_wrong_checksum_is_a_torn_tail() {
    let first = journal(&[b"begin"]);
    let mut last = encode(b"half written").unwrap();
    let end = last.len();
    last[end - 1] ^= 0x01;
    let mut bytes = first.clone();
    bytes.extend_from_slice(&last);
    let reading = read_all(&bytes);
    assert_eq!(reading.damage, None);
    assert_eq!(reading.records, [b"begin".as_slice()]);
    assert_eq!(reading.valid_len, first.len());
}

#[test]
fn a_tail_of_zero_bytes_is_a_torn_tail() {
    let first = journal(&[b"begin", b"middle"]);
    for zeros in [1_usize, 3, 4, 7, 8, 9, 64, 4096] {
        let mut bytes = first.clone();
        bytes.extend(std::iter::repeat_n(0_u8, zeros));
        let reading = read_all(&bytes);
        assert_eq!(reading.damage, None, "{zeros} zeros");
        assert_eq!(reading.records.len(), 2, "{zeros} zeros");
        assert_eq!(reading.valid_len, first.len(), "{zeros} zeros");
    }
}

#[test]
fn a_damaged_record_before_the_tail_names_its_index() {
    let payloads: [&[u8]; 4] = [b"zero", b"one", b"two", b"three"];
    let whole = journal(&payloads);
    let mut offsets = Vec::new();
    let mut at = 0;
    for payload in payloads {
        offsets.push(at);
        at += payload.len() + 8;
    }
    // One flipped bit in any byte of any record but the last, the length's four bytes included
    // (a length that points past the journal's end has a valid record after it). The records before
    // the damage come back with it.
    for index in 0..payloads.len() - 1 {
        let record_len = payloads[index].len() + 8;
        for byte in 0..record_len {
            let mut bytes = whole.clone();
            bytes[offsets[index] + byte] ^= 0x01;
            let reading = read_all(&bytes);
            assert_eq!(
                reading.damage,
                Some(FramingError::Damaged {
                    index,
                    offset: offsets[index]
                }),
                "record {index}, byte {byte}"
            );
            assert_eq!(
                reading.records,
                payloads[..index],
                "record {index}, byte {byte}"
            );
            assert_eq!(
                reading.valid_len, offsets[index],
                "record {index}, byte {byte}"
            );
            assert_eq!(reading.torn_len(bytes.len()), 0);
        }
    }
}

#[test]
fn a_length_that_runs_past_the_end_with_valid_records_after_it_is_damage_not_a_tail() {
    let first = journal(&[b"begin"]);
    let damaged = encode(b"the second row").unwrap();
    let later = journal(&[b"third", b"fourth"]);
    // The second record's length grows to run past the end of the journal.
    let mut bytes = first.clone();
    bytes.extend_from_slice(&damaged);
    bytes.extend_from_slice(&later);
    let grown = u32::try_from(bytes.len()).unwrap();
    bytes[first.len()..first.len() + 4].copy_from_slice(&grown.to_le_bytes());
    let reading = read_all(&bytes);
    assert_eq!(
        reading.damage,
        Some(FramingError::Damaged {
            index: 1,
            offset: first.len()
        })
    );
    assert_eq!(reading.records, [b"begin".as_slice()]);
    assert_eq!(reading.valid_len, first.len());

    // The same record as the last thing in the file is a cut write, and nothing is damaged.
    let mut cut = first.clone();
    cut.extend_from_slice(&damaged);
    cut[first.len()..first.len() + 4].copy_from_slice(&grown.to_le_bytes());
    let reading = read_all(&cut);
    assert_eq!(reading.damage, None);
    assert_eq!(reading.records, [b"begin".as_slice()]);
    assert_eq!(reading.torn_len(cut.len()), damaged.len());
}

#[test]
fn a_failed_checksum_whose_length_ends_exactly_at_the_end_is_damage_when_a_valid_record_follows_its_start()
 {
    let first = journal(&[b"begin"]);
    let second = encode(b"the second row").unwrap();
    let later = journal(&[b"third", b"fourth"]);
    // The second record's length grows until its record ends exactly where the journal ends, so
    // its checksum fails and the records that really follow lie inside it.
    let mut bytes = first.clone();
    bytes.extend_from_slice(&second);
    bytes.extend_from_slice(&later);
    let length = u32::try_from(bytes.len() - first.len() - 8).unwrap();
    bytes[first.len()..first.len() + 4].copy_from_slice(&length.to_le_bytes());
    let reading = read_all(&bytes);
    assert_eq!(
        reading.damage,
        Some(FramingError::Damaged {
            index: 1,
            offset: first.len()
        })
    );
    assert_eq!(reading.records, [b"begin".as_slice()]);
    assert_eq!(reading.valid_len, first.len());
    assert_eq!(reading.torn_len(bytes.len()), 0);

    // The first record of a journal is no different: its rows are not dropped as a torn tail.
    let mut whole = second.clone();
    whole.extend_from_slice(&later);
    let length = u32::try_from(whole.len() - 8).unwrap();
    whole[..4].copy_from_slice(&length.to_le_bytes());
    let reading = read_all(&whole);
    assert_eq!(
        reading.damage,
        Some(FramingError::Damaged {
            index: 0,
            offset: 0
        })
    );
    assert!(reading.records.is_empty());

    // A last record that was written whole in length but not in content has no valid record in
    // it, and is still a torn tail.
    let mut torn = first.clone();
    let mut last =
        encode(b"a last record with enough bytes to hold a second record's worth").unwrap();
    let at = last.len() / 2;
    last[at] ^= 0xff;
    torn.extend_from_slice(&last);
    let reading = read_all(&torn);
    assert_eq!(reading.damage, None);
    assert_eq!(reading.valid_len, first.len());
}

#[test]
fn a_length_over_the_limit_is_damage_not_a_tail() {
    let mut bytes = journal(&[b"begin"]);
    let length = u32::try_from(MAX_RECORD + 1).unwrap();
    bytes.extend_from_slice(&length.to_le_bytes());
    bytes.extend_from_slice(b"only a few bytes follow");
    let reading = read_all(&bytes);
    assert_eq!(
        reading.damage,
        Some(FramingError::Damaged {
            index: 1,
            offset: 13
        })
    );
    assert_eq!(reading.records, [b"begin".as_slice()]);
}

#[test]
fn a_record_may_be_as_long_as_the_limit_and_no_longer() {
    let payload = vec![0xA5_u8; MAX_RECORD];
    let framed = encode(&payload).unwrap();
    let reading = read_all(&framed);
    assert_eq!(reading.damage, None);
    assert_eq!(reading.records.len(), 1);
    assert_eq!(reading.records[0], payload.as_slice());
    assert_eq!(
        encode(&vec![0_u8; MAX_RECORD + 1]),
        Err(FramingError::TooLong(MAX_RECORD + 1))
    );
}

// The cases below read the file a group of records leaves after a stop of the process that cuts the
// group's write. A stop of the process is all they show: a loss of power may leave other bytes.

const GROUP: [&[u8]; 3] = [
    b"the first row of the group",
    b"the second row of the group, long enough to be cut in many places",
    b"the third row of the group",
];

/// The group as one buffer, as a writer makes it, and where each row starts.
fn group() -> (Vec<u8>, [usize; 3]) {
    let mut bytes = Vec::new();
    let mut starts = [0; 3];
    for (start, payload) in starts.iter_mut().zip(GROUP) {
        *start = bytes.len();
        bytes.extend(encode(payload).unwrap());
    }
    (bytes, starts)
}

/// Control: the group's first row landed and the others never did, so the file keeps the group's
/// length and holds zeros from the second row's start.
#[test]
fn zeros_from_the_start_of_a_row_to_the_end_of_a_group_are_a_torn_tail() {
    let (group, starts) = group();
    let mut bytes = group;
    bytes[starts[1]..].fill(0);
    let reading = read_all(&bytes);
    assert_eq!(reading.damage, None);
    assert_eq!(reading.records, GROUP[..1]);
    assert_eq!(reading.valid_len, starts[1]);
    assert_eq!(reading.torn_len(bytes.len()), bytes.len() - starts[1]);
}

/// Control: a row whose checksum fails is damage when a non-zero byte follows it, whether the byte
/// comes right after the row or far into the zeros, so a hole is never read as a cut.
#[test]
fn a_failed_row_with_a_non_zero_byte_after_it_is_damage_however_far_the_byte_is() {
    let (group, starts) = group();
    let zeros = group.len() - starts[2] + 64;
    for offset in [0, 1, 40, zeros - 1] {
        let mut bytes = group[..starts[2]].to_vec();
        *bytes.last_mut().unwrap() ^= 0x01;
        bytes.resize(starts[2] + zeros, 0);
        bytes[starts[2] + offset] = 0x01;
        let reading = read_all(&bytes);
        assert_eq!(
            reading.damage,
            Some(FramingError::Damaged {
                index: 1,
                offset: starts[1]
            }),
            "byte {offset} after the row"
        );
        assert_eq!(reading.records, GROUP[..1], "byte {offset} after the row");
        assert_eq!(reading.valid_len, starts[1], "byte {offset} after the row");
        assert_eq!(reading.torn_len(bytes.len()), 0);
    }
}

/// A group cut inside its second row at any offset, the file keeping the group's length with zeros
/// after the cut, is a torn tail: the first row is read, and the file is cut back to the second
/// row's start.
#[test]
fn a_group_cut_inside_its_second_row_with_zeros_after_the_cut_is_a_torn_tail() {
    let (group, starts) = group();
    for cut in starts[1] + 1..starts[2] {
        let mut bytes = group.clone();
        bytes[cut..].fill(0);
        let reading = read_all(&bytes);
        assert_eq!(reading.damage, None, "cut {cut}");
        assert_eq!(reading.records, GROUP[..1], "cut {cut}");
        assert_eq!(reading.valid_len, starts[1], "cut {cut}");
        assert_eq!(reading.torn_len(bytes.len()), bytes.len() - starts[1]);
    }
}

/// Control: a group cut inside its second row, the file ending at the cut, is a torn tail.
#[test]
fn a_group_cut_inside_its_second_row_with_the_file_ending_there_is_a_torn_tail() {
    let (group, starts) = group();
    for cut in starts[1] + 1..starts[2] {
        let reading = read_all(&group[..cut]);
        assert_eq!(reading.damage, None, "cut {cut}");
        assert_eq!(reading.records, GROUP[..1], "cut {cut}");
        assert_eq!(reading.valid_len, starts[1], "cut {cut}");
        assert_eq!(reading.torn_len(cut), cut - starts[1]);
    }
}

/// Control: a group cut between two rows loses the later rows and nothing else, whether the file
/// ends there or keeps the group's length with zeros after the cut.
#[test]
fn a_group_cut_between_two_rows_loses_the_later_rows_only() {
    let (group, starts) = group();
    let ending = read_all(&group[..starts[2]]);
    assert_eq!(ending.damage, None);
    assert_eq!(ending.records, GROUP[..2]);
    assert_eq!(ending.valid_len, starts[2]);
    assert_eq!(ending.torn_len(starts[2]), 0);

    let mut kept = group.clone();
    kept[starts[2]..].fill(0);
    let zero_filled = read_all(&kept);
    assert_eq!(zero_filled.damage, None);
    assert_eq!(zero_filled.records, GROUP[..2]);
    assert_eq!(zero_filled.valid_len, starts[2]);
    assert_eq!(zero_filled.torn_len(kept.len()), kept.len() - starts[2]);
}

/// Control: a hole in an earlier row with a later row intact is damage, and the rows before the
/// hole are kept: the later row shows that nothing was cut.
#[test]
fn a_hole_in_an_earlier_row_with_a_later_row_intact_is_damage() {
    let (group, starts) = group();
    let mut bytes = group;
    bytes[starts[1] + 10..starts[1] + 16].fill(0);
    let reading = read_all(&bytes);
    assert_eq!(
        reading.damage,
        Some(FramingError::Damaged {
            index: 1,
            offset: starts[1]
        })
    );
    assert_eq!(reading.records, GROUP[..1]);
    assert_eq!(reading.valid_len, starts[1]);
    assert_eq!(reading.torn_len(bytes.len()), 0);
}

/// Control: a row whose checksum fails with only zeros after it is still damage when a valid record
/// begins inside the row's own bytes: its length is the damage, and nothing was cut.
#[test]
fn a_failed_row_with_only_zeros_after_it_is_damage_when_a_valid_record_begins_inside_it() {
    let first = encode(GROUP[0]).unwrap();
    let mut payload = vec![0xAA_u8; 8];
    payload.extend(encode(b"a record inside another").unwrap());
    let mut failed = encode(&payload).unwrap();
    *failed.last_mut().unwrap() ^= 0x01;
    let mut bytes = first.clone();
    bytes.extend(failed);
    bytes.resize(bytes.len() + 100, 0);
    let reading = read_all(&bytes);
    assert_eq!(
        reading.damage,
        Some(FramingError::Damaged {
            index: 1,
            offset: first.len()
        })
    );
    assert_eq!(reading.records, GROUP[..1]);
    assert_eq!(reading.valid_len, first.len());
    assert_eq!(reading.torn_len(bytes.len()), 0);
}
