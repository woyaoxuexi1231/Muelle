//! Fork-only radio helpers for the custom control center: read and switch
//! Wi-Fi/Bluetooth radios with a bounded wait.

use std::time::{Duration, Instant};

use windows::{
    Devices::Radios::{Radio, RadioKind, RadioState},
    core::RuntimeType,
};
use windows_future::{AsyncOperationCompletedHandler, AsyncStatus, IAsyncOperation};

/// Waits for a WinRT async operation up to `timeout`, returning its result.
fn wait_operation<T: RuntimeType>(operation: &IAsyncOperation<T>, timeout: Duration) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let _ = operation.SetCompleted(&AsyncOperationCompletedHandler::new(move |_, _| {
        let _ = tx.send(());
        Ok(())
    }));
    let deadline = Instant::now() + timeout;
    loop {
        match operation.Status().ok()? {
            AsyncStatus::Started => {
                let left = deadline.checked_duration_since(Instant::now())?;
                if rx.recv_timeout(left).is_err() {
                    let _ = operation.Cancel();
                    return None;
                }
            }
            _ => return operation.GetResults().ok(),
        }
    }
}

/// Fresh state of a radio of `kind`: `None` when there is no such radio.
pub fn kind_enabled(kind: RadioKind) -> Option<bool> {
    let operation = Radio::GetRadiosAsync().ok()?;
    let radios = wait_operation(&operation, Duration::from_millis(1200))?;
    let size = radios.Size().ok()?;
    for index in 0..size {
        let Ok(radio) = radios.GetAt(index) else {
            continue;
        };
        if radio.Kind().ok()? == kind {
            return Some(radio.State().ok()? == RadioState::On);
        }
    }
    None
}

/// Switches every radio of `kind` on or off; true when at least one existed
/// and every switch was accepted.
pub fn set_kind(kind: RadioKind, on: bool) -> bool {
    if let Ok(request) = Radio::RequestAccessAsync() {
        let _ = wait_operation(&request, Duration::from_millis(1500));
    }
    let Ok(operation) = Radio::GetRadiosAsync() else {
        return false;
    };
    let Some(radios) = wait_operation(&operation, Duration::from_millis(1500)) else {
        return false;
    };
    let Ok(size) = radios.Size() else {
        return false;
    };
    let state = if on { RadioState::On } else { RadioState::Off };
    let (mut found, mut ok) = (false, true);
    for index in 0..size {
        let Ok(radio) = radios.GetAt(index) else {
            continue;
        };
        if radio.Kind().ok() != Some(kind) {
            continue;
        }
        found = true;
        match radio.SetStateAsync(state) {
            Ok(change) => {
                if wait_operation(&change, Duration::from_millis(2000)).is_none() {
                    ok = false;
                }
            }
            Err(_) => ok = false,
        }
    }
    found && ok
}