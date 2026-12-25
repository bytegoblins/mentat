//! Blocks of the index for `match`, valid and broken, and its list of rows. The first byte says which check the
//! rest is for.
#![no_main]

use libfuzzer_sys::arbitrary::{Arbitrary, Result, Unstructured};
use libfuzzer_sys::fuzz_target;
use mentat_datalog::fuzz;

fn check(kind: u8, u: &mut Unstructured<'_>) -> Result<()> {
    match kind % 4 {
        0 => fuzz::broken(
            i64::arbitrary(u)?,
            u.peek_bytes(u.len()).unwrap_or_default(),
        ),
        1 => {
            let (most, again) = <(u8, bool)>::arbitrary(u)?;
            fuzz::blocks(&Vec::arbitrary(u)?, most.into(), again);
        }
        2 => {
            let most = u8::arbitrary(u)?;
            fuzz::words(&Arbitrary::arbitrary(u)?, most.into());
        }
        _ => {
            let first = i64::arbitrary(u)?;
            fuzz::runs(first, &Vec::arbitrary(u)?);
        }
    }
    Ok(())
}

fuzz_target!(|data: &[u8]| {
    if let Some((kind, rest)) = data.split_first() {
        // Too short for this check.
        let _ = check(*kind, &mut Unstructured::new(rest));
    }
});
