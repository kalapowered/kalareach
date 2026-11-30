//! The one query of a registry value, and how its answer is told.
//!
//! A value is asked for once, into a buffer of exactly [`VALUE_LIMIT`] bytes that the reader owns.
//! The type and the count of that query are the value's: nothing is allocated from a size the
//! registry reports, nothing is asked again, and nothing is asked twice, so a value that changes
//! between two queries cannot be read with the type or the length of the first.

#![allow(dead_code)]

use windows_registry::{Key, Type};

use super::VALUE_LIMIT;

/// What the one query of a value gave.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Queried<'a> {
    /// The value: the type that the query returned and the bytes up to the count that it returned.
    /// A value of exactly [`VALUE_LIMIT`] bytes is held, and an empty one is held, empty.
    Held(Type, &'a [u8]),
    /// The value does not exist.
    Absent,
    /// The value is longer than [`VALUE_LIMIT`].
    Over,
    /// The registry refused the query.
    Refused,
    /// Any other failure, and a name that cannot be asked for.
    Failed,
}

/// What an error of the registry says about a key or a value.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Failure {
    /// The key or the value does not exist.
    Absent,
    /// The value is longer than the buffer it was asked into.
    Over,
    /// Access was refused.
    Refused,
    /// Any other error.
    Other,
}

/// What the `HRESULT` of a registry error says.
pub(super) const fn failure(_code: i32) -> Failure {
    Failure::Other
}

/// Asks for the value `name` once, through `query`, which is given the name as terminated UTF-16
/// and the whole buffer, and answers with the type and the count of its one query.
fn query_with<'a>(
    _name: &str,
    _buffer: &'a mut [u8; VALUE_LIMIT],
    _query: impl FnOnce(&[u16], &mut [u8]) -> Result<(Type, usize), i32>,
) -> Queried<'a> {
    Queried::Failed
}

/// Asks for the value `name` of `key` with one query into `buffer`.
pub(super) fn query<'a>(key: &Key, name: &str, buffer: &'a mut [u8; VALUE_LIMIT]) -> Queried<'a> {
    let _ = (key, name, buffer);
    Queried::Failed
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    const FILE_NOT_FOUND: i32 = 0x8007_0002_u32 as i32;
    const PATH_NOT_FOUND: i32 = 0x8007_0003_u32 as i32;
    const ACCESS_DENIED: i32 = 0x8007_0005_u32 as i32;
    const MORE_DATA: i32 = 0x8007_00EA_u32 as i32;

    /// KR-REQ-10.02: a value is asked for with one query into a buffer of exactly the value limit:
    /// the query is given the whole buffer, and is made once.
    #[test]
    fn the_query_is_made_once_into_a_buffer_of_exactly_the_value_limit() {
        let mut buffer = [0xaa; VALUE_LIMIT];
        let calls = Cell::new(0);
        let capacity = Cell::new(0);
        let queried = query_with("ProxyServer", &mut buffer, |_, slot| {
            calls.set(calls.get() + 1);
            capacity.set(slot.len());
            Ok((Type::Bytes, 0))
        });
        assert_eq!(calls.get(), 1, "the value was asked for once");
        assert_eq!(capacity.get(), VALUE_LIMIT, "the buffer is the value limit");
        assert_eq!(queried, Queried::Held(Type::Bytes, &[]));
    }

    /// KR-REQ-10.02: an answer that says more data follows is a value over the limit, and no
    /// second query follows it. The registry's own call drops the size it says is needed, so
    /// nothing here is allocated from that size: the answer is over, after one query.
    #[test]
    fn more_data_is_a_value_over_the_limit_and_no_second_query_follows() {
        let mut buffer = [0; VALUE_LIMIT];
        let calls = Cell::new(0);
        let queried = query_with("ProxyOverride", &mut buffer, |_, _| {
            calls.set(calls.get() + 1);
            Err(MORE_DATA)
        });
        assert_eq!(queried, Queried::Over);
        assert_eq!(calls.get(), 1, "no second query after more data");
    }

    /// KR-REQ-10.02: a short answer is the bytes of its own count and nothing of the buffer beyond
    /// them, although the buffer beyond them holds what is not zero; a count of nothing is an empty
    /// value that is there.
    #[test]
    fn a_short_answer_is_the_bytes_of_its_own_count_and_nothing_beyond() {
        let mut buffer = [0xaa; VALUE_LIMIT];
        let queried = query_with("DefaultConnectionSettings", &mut buffer, |_, slot| {
            slot[..3].copy_from_slice(&[1, 2, 3]);
            Ok((Type::Bytes, 3))
        });
        assert_eq!(queried, Queried::Held(Type::Bytes, &[1, 2, 3]));
        let mut buffer = [0xaa; VALUE_LIMIT];
        let queried = query_with("AutoConfigURL", &mut buffer, |_, _| Ok((Type::String, 0)));
        assert_eq!(queried, Queried::Held(Type::String, &[]));
    }

    /// KR-REQ-10.02: the type is the one the query returned, whatever it is: nothing here takes a
    /// type for the one the caller expects.
    #[test]
    fn the_type_is_the_one_the_query_returned() {
        for kind in [
            Type::U32,
            Type::U64,
            Type::String,
            Type::ExpandString,
            Type::MultiString,
            Type::Bytes,
            Type::Other(77),
        ] {
            let mut buffer = [0; VALUE_LIMIT];
            let queried = query_with("ProxyEnable", &mut buffer, |_, _| Ok((kind, 4)));
            assert_eq!(queried, Queried::Held(kind, &[0, 0, 0, 0]));
        }
    }

    /// KR-REQ-10.02: a value of exactly the limit is held; a count beyond the buffer is no value
    /// and no panic.
    #[test]
    fn a_value_of_exactly_the_limit_is_held_and_a_count_beyond_the_buffer_is_not() {
        let mut buffer = [7; VALUE_LIMIT];
        let queried = query_with("DefaultConnectionSettings", &mut buffer, |_, _| {
            Ok((Type::Bytes, VALUE_LIMIT))
        });
        match queried {
            Queried::Held(Type::Bytes, bytes) => {
                assert_eq!(bytes.len(), VALUE_LIMIT);
                assert!(bytes.iter().all(|byte| *byte == 7));
            }
            other => panic!("a value of exactly the limit was not held: {other:?}"),
        }
        let mut buffer = [7; VALUE_LIMIT];
        let queried = query_with("DefaultConnectionSettings", &mut buffer, |_, _| {
            Ok((Type::Bytes, VALUE_LIMIT + 1))
        });
        assert_eq!(queried, Queried::Failed);
    }

    /// KR-REQ-10.02: a value or key that is not there, one that is more than the buffer holds, one
    /// the registry refuses and any other error are four answers, at the query and at the open of
    /// a key alike: only the two not-found codes are absent.
    #[test]
    fn absent_is_told_from_refused_from_over_from_any_other_error() {
        let cases = [
            (FILE_NOT_FOUND, Failure::Absent, Queried::Absent),
            (PATH_NOT_FOUND, Failure::Absent, Queried::Absent),
            (ACCESS_DENIED, Failure::Refused, Queried::Refused),
            (MORE_DATA, Failure::Over, Queried::Over),
            // ERROR_INVALID_DATA, ERROR_INVALID_PARAMETER, E_FAIL, ERROR_NOT_ENOUGH_MEMORY.
            (0x8007_000D_u32 as i32, Failure::Other, Queried::Failed),
            (0x8007_0057_u32 as i32, Failure::Other, Queried::Failed),
            (0x8000_4005_u32 as i32, Failure::Other, Queried::Failed),
            (0x8007_000E_u32 as i32, Failure::Other, Queried::Failed),
            // The same low bits of another facility, and a bare Win32 code, are not those errors.
            (0x8001_0002_u32 as i32, Failure::Other, Queried::Failed),
            (2, Failure::Other, Queried::Failed),
            (5, Failure::Other, Queried::Failed),
        ];
        for (code, expected_failure, expected) in cases {
            let mut buffer = [0; VALUE_LIMIT];
            assert_eq!(
                query_with("ProxyEnable", &mut buffer, |_, _| Err(code)),
                expected,
                "the query's answer to {code:#x}"
            );
            assert_eq!(
                failure(code),
                expected_failure,
                "the open's answer to {code:#x}"
            );
        }
    }

    /// KR-REQ-10.02: the name is asked for as UTF-16 with one terminator at its end, and a name
    /// with a NUL in it is not asked for at all: the registry would read it up to that NUL, as
    /// another name.
    #[test]
    fn the_name_is_terminated_once_and_a_name_with_a_nul_is_not_asked_for() {
        let mut buffer = [0; VALUE_LIMIT];
        let seen = RefCell::new(Vec::new());
        let queried = query_with("Proxy\u{e9}Server", &mut buffer, |name, _| {
            seen.borrow_mut().extend_from_slice(name);
            Err(FILE_NOT_FOUND)
        });
        assert_eq!(queried, Queried::Absent);
        let mut expected: Vec<u16> = "Proxy\u{e9}Server".encode_utf16().collect();
        expected.push(0);
        assert_eq!(*seen.borrow(), expected);
        for name in ["Proxy\0Server", "\0", "ProxyServer\0"] {
            let calls = Cell::new(0);
            let mut buffer = [0; VALUE_LIMIT];
            let queried = query_with(name, &mut buffer, |_, _| {
                calls.set(calls.get() + 1);
                Ok((Type::Bytes, 0))
            });
            assert_eq!(queried, Queried::Failed, "the name {name:?}");
            assert_eq!(calls.get(), 0, "the name {name:?} was asked for");
        }
    }
}
