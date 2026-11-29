use serde_json::{Map, Value};
use std::ptr::null;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Networking::NetworkListManager::*;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_MULTITHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::core::Interface;
use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows_sys::Win32::System::SystemInformation::GetLocalTime;

struct Com(bool);
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn metered(cost: u32) -> Option<bool> {
    // Respect roaming/caps even if the base interface is marked unrestricted.
    let constrained = NLM_CONNECTION_COST_ROAMING.0
        | NLM_CONNECTION_COST_OVERDATALIMIT.0
        | NLM_CONNECTION_COST_APPROACHINGDATALIMIT.0;
    if cost & constrained as u32 != 0 {
        return Some(true);
    }
    match cost & 0xffff {
        1 => Some(false),    // NLM_CONNECTION_COST_UNRESTRICTED
        2 | 4 => Some(true), // NLM_CONNECTION_COST_FIXED or VARIABLE
        _ => None,
    }
}

fn network(out: &mut Map<String, Value>) {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        return;
    }
    // Already an STA? Use that apartment without changing or uninitializing it.
    let _com = Com(hr.is_ok());
    let Ok(manager): windows::core::Result<INetworkListManager> = (unsafe {
        CoCreateInstance(
            &NetworkListManager,
            None,
            CLSCTX_INPROC_SERVER | CLSCTX_LOCAL_SERVER,
        )
    }) else {
        return;
    };
    if let Ok(on) = unsafe { manager.IsConnected() } {
        out.insert("online".into(), (on.0 != 0).into());
    }
    if let Ok(costs) = manager.cast::<INetworkCostManager>() {
        let mut cost = 0;
        if unsafe { costs.GetCost(&mut cost, null()) }.is_ok() {
            if let Some(v) = metered(cost) {
                out.insert("metered".into(), v.into());
            }
        }
    }
}

fn power(out: &mut Map<String, Value>, flag: u8, saver: u8) {
    if flag != 255 {
        out.insert("charging".into(), (flag & 8 != 0 && flag & 128 == 0).into());
    }
    if saver <= 1 {
        out.insert("powerSaving".into(), (saver == 1).into());
    }
}

/// One native snapshot. No outbound probe, timer, subscriptions, wakeups or guessed defaults.
/// `online` includes a LAN-only connection; it does not attest reachability of an NF.
pub fn device_facts() -> Value {
    let mut out = Map::new();
    network(&mut out);
    let mut status = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut status) } != 0 {
        power(&mut out, status.BatteryFlag, status.SystemStatusFlag);
    }
    let mut local = SYSTEMTIME::default();
    unsafe {
        GetLocalTime(&mut local);
    }
    if local.wHour < 24 && local.wMinute < 60 {
        out.insert(
            "minuteOfDay".into(),
            (local.wHour * 60 + local.wMinute).into(),
        );
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_cost_or_battery_fields_are_omitted_not_defaulted() {
        let mut m = Map::new();
        power(&mut m, 255, 255);
        assert!(m.is_empty());
        power(&mut m, 8, 0);
        assert_eq!(m["charging"], true);
        assert_eq!(m["powerSaving"], false);
        assert_eq!(metered(0), None);
        assert_eq!(metered(1), Some(false));
        assert_eq!(metered(4), Some(true));
        assert_eq!(
            metered(1 | NLM_CONNECTION_COST_ROAMING.0 as u32),
            Some(true)
        );
    }
    #[test]
    fn live_device_snapshot_contains_a_local_minute_without_an_endpoint() {
        let facts = device_facts();
        assert!(facts["minuteOfDay"].as_u64().is_some_and(|m| m < 1440));
        for key in ["metered", "online", "powerSaving", "charging"] {
            assert!(facts.get(key).is_none_or(Value::is_boolean));
        }
    }
}
