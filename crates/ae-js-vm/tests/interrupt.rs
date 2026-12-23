//! Interrupt flag checks at loop back-edges, call entry, and native loops (JS-03).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use ae_js_vm::{Realm, VmError};

/// One measured interruption of `while (true) {}`.
fn interrupt_round() -> Result<Duration, VmError> {
    let mut realm = Realm::new()?;
    let flag = realm.interrupt_handle();
    let (sent_tx, sent_rx) = std::sync::mpsc::channel();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        let signaled_at = Instant::now();
        flag.store(true, Ordering::Release);
        let _ = sent_tx.send(signaled_at);
    });
    let outcome = realm.eval("while (true) {}");
    let finished_at = Instant::now();
    let signaled_at = sent_rx
        .recv()
        .map_err(|err| VmError::Host(err.to_string()))?;
    let _ = watchdog.join();
    let Err(err) = outcome else {
        return Err(VmError::Host(
            "while (true) {} must stop on interrupt".to_owned(),
        ));
    };
    if !err.to_string().contains("script interrupted") {
        return Err(VmError::Host(format!("unexpected error: {err}")));
    }
    Ok(finished_at.saturating_duration_since(signaled_at))
}

#[test]
fn while_true_stops_within_100ms_on_interrupt_request() -> Result<(), VmError> {
    // The latency is judged only in a round the host did not disturb at
    // thread grain (own-CPU steal, migration, scheduler run delay): a
    // virtualized host can take tens of milliseconds from the busy loop,
    // which is host time, not interrupt latency. The 100 ms limit itself
    // is unchanged.
    let (latency, verdict) =
        ae_base::host_timing::valid_timing_round(20, Duration::from_millis(5), interrupt_round)
            .map_err(|unfit| VmError::Host(unfit.to_string()))?;
    let latency = latency?;
    assert!(
        latency < Duration::from_millis(100),
        "interrupt latency {latency:?} exceeded 100 ms in a clean round ({verdict})"
    );
    Ok(())
}

#[test]
fn try_catch_cannot_swallow_interrupt_and_clear_resumes_execution() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    let flag = realm.interrupt_handle();
    let watchdog = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(10));
        flag.store(true, Ordering::Release);
    });
    let outcome = realm.eval("try { while (true) {} } catch (e) { 'caught'; }");
    let _ = watchdog.join();
    let Err(err) = outcome else {
        return Err(VmError::Host(
            "catch must not swallow host interrupt".to_owned(),
        ));
    };
    assert!(err.to_string().contains("script interrupted"), "{err}");

    realm.clear_interrupt();
    assert_eq!(realm.eval("1 + 2")?.value, "3");
    Ok(())
}

#[test]
fn call_entry_interrupt_stops_call_without_loops() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    realm.eval("function f(x) { return x + 1; }")?;
    realm.request_interrupt();
    let Err(err) = realm.eval("f(41);") else {
        return Err(VmError::Host(
            "call entry must honor pending interrupt".to_owned(),
        ));
    };
    assert!(err.to_string().contains("script interrupted"), "{err}");

    realm.clear_interrupt();
    assert_eq!(realm.eval("f(41)")?.value, "42");
    Ok(())
}

#[test]
fn finite_fuel_remains_available_for_tests() -> Result<(), VmError> {
    let mut realm = Realm::new()?;
    realm.set_instruction_fuel(500);
    let Err(err) = realm.eval("var i = 0; while (i < 10000) { i += 1; }") else {
        return Err(VmError::Host(
            "explicit finite fuel must still stop test script".to_owned(),
        ));
    };
    assert!(
        err.to_string().contains("instruction fuel exhausted"),
        "{err}"
    );
    Ok(())
}
