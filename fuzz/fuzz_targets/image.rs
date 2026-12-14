#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    qemu_fs::fuzz::exercise_bytes(data);
});
