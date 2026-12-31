//! Only the adapter's libtest process has a rendezvous. The reader and the
//! executor are the real stdio threads and only the reader can set the token.
use super::*;

thread_local! {
    static PAUSE_BEFORE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(super) fn checkpoint(key: &str, step: usize, changed: u64, token: &AtomicBool) {
    if key != "cancel-key" || PAUSE_BEFORE.get() != step {
        return;
    }
    assert!(!token.load(Ordering::Acquire));
    println!("ready {step} {changed}");
    let start = Instant::now();
    while !token.load(Ordering::Acquire) {
        assert!(
            start.elapsed() < Duration::from_secs(15),
            "missing wire cancellation"
        );
        thread::yield_now();
    }
}

#[test]
fn transport() -> Result<(), Box<dyn std::error::Error>> {
    // A CLI key can also be cancelled before its registration.
    let controls = Arc::new(ControlRegistry::default());
    assert!(handle_control_line(
        &controls,
        r#"{"session":"cancel","control":{"key":"edit","action":"cancel"}}"#,
        false
    ));
    assert!(controls.register("cancel", "edit").load(Ordering::Acquire));

    // The protocol integration tests run this test alone as a stdio server.
    if let Ok(route) = std::env::var("ENERGON_TEST_TRANSPORT") {
        PAUSE_BEFORE.set(std::env::var("ENERGON_TEST_STEP")?.parse()?);
        println!("transport ready");
        let status = match route.as_str() {
            "mcp" => run_mcp(None),
            "cli" => cli_jsonl(),
            _ => return Err("unknown test transport".into()),
        };
        assert_eq!(status, ExitCode::SUCCESS);
    }
    Ok(())
}
