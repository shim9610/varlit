#![no_main]

use libfuzzer_sys::fuzz_target;

#[path = "../src/append_log.rs"]
mod append_log;
#[path = "../src/faulty_storage.rs"]
mod faulty_storage;

fuzz_target!(|data: &[u8]| append_log::run(data));
