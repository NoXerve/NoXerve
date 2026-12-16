//! Package manifests (protocol section 8.4): any text a package carries.
//! Parsing must not panic, and what parses answers questions about it.
#![no_main]

use libfuzzer_sys::fuzz_target;
use noxerve_pkg::Manifest;

fuzz_target!(|data: &[u8]| {
    let Ok(text) = std::str::from_utf8(data) else {
        return;
    };
    let Ok(manifest) = Manifest::parse(text) else {
        return;
    };
    let _ = manifest.file_name();
    for function in ["echo", "[constructor]session", "[method]session.greet"] {
        let _ = manifest.law_of(None, function);
        for interface in &manifest.interfaces.exports {
            let _ = manifest.law_of(Some(interface), function);
        }
    }
});
