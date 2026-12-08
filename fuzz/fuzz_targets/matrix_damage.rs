#![no_main]

use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    varlit_fuzz::matrix_damage::run(data);
});
