use std::error::Error;
use std::thread;
use std::time::Instant;

use esp_idf_svc::sys::{EspError, uxTaskGetStackHighWaterMark};
use feder_core::key::{ActorKeyPair, sign_draft_cavage, verify_draft_cavage};

use super::{log_heap, measure_heap_minimum};

const PRIVATE_KEY_PEM: &str =
    include_str!("../../../../crates/feder-core/tests/fixtures/rsa-private-key.pem");
const PUBLIC_KEY_PEM: &str =
    include_str!("../../../../crates/feder-core/tests/fixtures/rsa-public-key.pem");
const HEADERS: [(&str, &str); 3] = [
    ("date", "Tue, 05 Mar 2024 07:49:44 GMT"),
    (
        "digest",
        "SHA-256=MV9b23bQeMQ7isAGTkoBZGErH853yGk0W/yUx1iU7dM=",
    ),
    ("host", "example.com"),
];
const TASK_STACK_BYTES: usize = 32 * 1024;

pub fn run() -> Result<(), Box<dyn Error>> {
    let key = ActorKeyPair::from_pem(PRIVATE_KEY_PEM.into(), PUBLIC_KEY_PEM.into())?;
    let header = measure("Cavage sign", move || {
        sign_draft_cavage(&key, "https://example.com/key", "POST", "/inbox", &HEADERS)
    })??;
    let signature = header
        .rsplit_once("signature=\"")
        .and_then(|(_, signature)| signature.strip_suffix('"'))
        .ok_or("Missing signature parameter")?
        .to_owned();

    measure("Cavage verify", {
        let signature = signature.clone();
        move || verify_draft_cavage(PUBLIC_KEY_PEM, "POST", "/inbox", &HEADERS, &signature)
    })??;
    if verify_draft_cavage(PUBLIC_KEY_PEM, "POST", "/other-inbox", &HEADERS, &signature).is_ok() {
        return Err("Verification accepted a modified request path".into());
    }
    log::info!("Cavage signature verified and changed path rejected");
    Ok(())
}

fn measure<T: Send + 'static>(
    phase: &'static str,
    operation: impl FnOnce() -> T + Send + 'static,
) -> Result<T, Box<dyn Error>> {
    let task = thread::Builder::new()
        .stack_size(TASK_STACK_BYTES)
        .spawn(move || -> Result<T, EspError> {
            log_heap(phase);
            let (result, elapsed, stack_free) = measure_heap_minimum(phase, || {
                let start = Instant::now();
                let result = operation();
                let elapsed = start.elapsed();
                // SAFETY: A null task handle selects this running FreeRTOS task.
                let stack_free = unsafe { uxTaskGetStackHighWaterMark(std::ptr::null_mut()) };
                (result, elapsed, stack_free as usize)
            })?;
            let stack_used = TASK_STACK_BYTES.saturating_sub(stack_free);
            log::info!(
                "{phase}: {} us elapsed, {stack_used} of {TASK_STACK_BYTES} stack bytes used, {stack_free} bytes minimum stack headroom",
                elapsed.as_micros(),
            );
            Ok(result)
        })?;

    Ok(task
        .join()
        .map_err(|_| "Signature measurement task panicked")??)
}
