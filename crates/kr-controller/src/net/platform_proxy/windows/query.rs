//! The one query of a registry value, and how its answer is told.
//!
//! A value is asked for once, into a buffer of exactly [`VALUE_LIMIT`] bytes that the reader owns.
//! The type and the count of that query are the value's: nothing is allocated from a size the
//! registry reports, nothing is asked again, and nothing is asked twice, so a value that changes
//! between two queries cannot be read with the type or the length of the first.
//!
//! This is the one module of the crate that holds unsafe code: the registry crate's safe calls
//! that read a value ask its size first and allocate it before any limit is checked, and keep the
//! type and the length of that first query.

#![expect(
    unsafe_code,
    reason = "the registry crate reads a value into a buffer of the caller's size only through an unsafe call"
)]

use windows_registry::{Key, Type};
use windows_strings::PCWSTR;

use super::VALUE_LIMIT;

/// `HRESULT_FROM_WIN32` of `ERROR_FILE_NOT_FOUND`.
const FILE_NOT_FOUND: u32 = 0x8007_0002;

/// `HRESULT_FROM_WIN32` of `ERROR_PATH_NOT_FOUND`.
const PATH_NOT_FOUND: u32 = 0x8007_0003;

/// `HRESULT_FROM_WIN32` of `ERROR_ACCESS_DENIED`.
const ACCESS_DENIED: u32 = 0x8007_0005;

/// `HRESULT_FROM_WIN32` of `ERROR_MORE_DATA`: the buffer is shorter than the value.
const MORE_DATA: u32 = 0x8007_00EA;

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

/// What the `HRESULT` of a registry error says: only the two not-found errors are absent.
pub(super) const fn failure(code: i32) -> Failure {
    match code as u32 {
        FILE_NOT_FOUND | PATH_NOT_FOUND => Failure::Absent,
        MORE_DATA => Failure::Over,
        ACCESS_DENIED => Failure::Refused,
        _ => Failure::Other,
    }
}

/// Asks for the value `name` once, through `query`, which is given the name as terminated UTF-16
/// and the whole buffer, and answers with the type and the count of its one query. The bytes are
/// the buffer up to that count. A name with a NUL in it is not asked for: the registry would read
/// it up to that NUL, as another name.
fn query_with<'a>(
    name: &str,
    buffer: &'a mut [u8; VALUE_LIMIT],
    query: impl FnOnce(&[u16], &mut [u8]) -> Result<(Type, usize), i32>,
) -> Queried<'a> {
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    if wide[..wide.len() - 1].contains(&0) {
        return Queried::Failed;
    }
    match query(&wide, buffer.as_mut_slice()) {
        Ok((kind, count)) => buffer
            .get(..count)
            .map_or(Queried::Failed, |bytes| Queried::Held(kind, bytes)),
        Err(code) => match failure(code) {
            Failure::Absent => Queried::Absent,
            Failure::Over => Queried::Over,
            Failure::Refused => Queried::Refused,
            Failure::Other => Queried::Failed,
        },
    }
}

/// Asks for the value `name` of `key` with one query into `buffer`: the one place that reaches
/// the registry for a value.
pub(super) fn query<'a>(key: &Key, name: &str, buffer: &'a mut [u8; VALUE_LIMIT]) -> Queried<'a> {
    query_with(name, buffer, |wide, slot| {
        // SAFETY: `raw_get_bytes` needs a name that is valid for reads up to and including its
        // next NUL. `wide` is the name as UTF-16 with one NUL, at its end: `query_with` refused
        // a name with a NUL in it, and holds `wide` until this closure has returned. The call
        // writes into `slot` only, which it is given with its length, and the registry crate
        // keeps the count it returns inside that slice.
        let (kind, bytes) = unsafe { key.raw_get_bytes(PCWSTR::from_raw(wide.as_ptr()), slot) }
            .map_err(|error| error.code().0)?;
        Ok((kind, bytes.len()))
    })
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
