use std::fmt::Write;

use sha2::{Digest, Sha256};

pub(crate) fn sha256_hex(hash: Sha256) -> String {
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(hex, "{byte:02x}").expect("writing to String cannot fail");
    }
    hex
}
