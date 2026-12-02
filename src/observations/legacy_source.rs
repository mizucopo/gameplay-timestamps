//! Compatibility with observations produced before the settings refactor.
use sha2::{Sha256, digest::common::hazmat::SerializableState};

use crate::hash::sha256_hex;

// Observations were keyed by the SHA-256 of a source prefix followed by the
// recording and analysis inputs. With default tools, the settings refactor
// is compatible with the prefixes produced at 36b5a9c and 7096128.
// Resume only for the exact reviewed source digest. Later analysis changes
// continue to invalidate older observations. The serialized prefixes are the
// SHA-256 states after hashing the twelve files listed in read_or_scan,
// with the historical model-source normalization and checkout line endings.
pub(super) fn path_source_prefixes(current: &Sha256) -> impl Iterator<Item = Sha256> + use<> {
    let states: &[[u8; 104]] = match sha256_hex(current.clone()).as_str() {
        CURRENT_LF => &LEGACY_LF,
        CURRENT_CRLF => &LEGACY_CRLF,
        _ => &[],
    };
    states
        .iter()
        .filter_map(|state| Sha256::deserialize(&(*state).into()).ok())
}

const CURRENT_LF: &str = "2d020eb70e414df4b183a18d3c6700c649cc2cfc23333dddad37fc75078f08da";

const LEGACY_LF: [[u8; 104]; 2] = [
    [
        206, 118, 116, 103, 104, 195, 66, 31, 132, 135, 129, 93, 223, 53, 216, 32, 129, 212, 64,
        174, 74, 40, 149, 243, 162, 72, 204, 201, 47, 152, 148, 120, 81, 15, 0, 0, 0, 0, 0, 0, 40,
        32, 32, 32, 32, 41, 59, 10, 32, 32, 32, 32, 32, 32, 32, 32, 125, 10, 32, 32, 32, 32, 32,
        32, 32, 32, 79, 107, 40, 40, 41, 41, 10, 32, 32, 32, 32, 125, 10, 125, 10, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
    [
        226, 147, 165, 249, 107, 41, 197, 252, 111, 171, 41, 94, 60, 210, 119, 5, 73, 66, 175, 67,
        255, 51, 25, 212, 202, 117, 123, 202, 166, 239, 46, 56, 63, 15, 0, 0, 0, 0, 0, 0, 52, 32,
        32, 125, 10, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 41, 59, 10, 32, 32, 32, 32,
        32, 32, 32, 32, 125, 10, 32, 32, 32, 32, 32, 32, 32, 32, 79, 107, 40, 40, 41, 41, 10, 32,
        32, 32, 32, 125, 10, 125, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
];

const CURRENT_CRLF: &str = "5ffd7e4c2220187844e510b11a73c39fe29badd580ca09d4e10e26a43d6ca0fe";

const LEGACY_CRLF: [[u8; 104]; 2] = [
    [
        179, 121, 97, 242, 130, 61, 135, 101, 132, 135, 252, 59, 172, 241, 222, 2, 152, 112, 120,
        122, 53, 85, 162, 136, 156, 163, 192, 114, 95, 79, 209, 33, 191, 15, 0, 0, 0, 0, 0, 0, 63,
        32, 32, 32, 32, 32, 32, 32, 125, 13, 10, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32, 32,
        41, 59, 13, 10, 32, 32, 32, 32, 32, 32, 32, 32, 125, 13, 10, 32, 32, 32, 32, 32, 32, 32,
        32, 79, 107, 40, 40, 41, 41, 13, 10, 32, 32, 32, 32, 125, 13, 10, 125, 13, 10,
    ],
    [
        59, 110, 84, 201, 139, 18, 14, 77, 42, 95, 190, 248, 75, 104, 242, 63, 3, 147, 135, 64,
        161, 222, 238, 100, 130, 210, 88, 1, 186, 5, 217, 193, 173, 15, 0, 0, 0, 0, 0, 0, 35, 32,
        32, 32, 32, 32, 32, 125, 13, 10, 32, 32, 32, 32, 32, 32, 32, 32, 79, 107, 40, 40, 41, 41,
        13, 10, 32, 32, 32, 32, 125, 13, 10, 125, 13, 10, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    ],
];
