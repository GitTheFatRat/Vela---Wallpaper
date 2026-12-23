//! Windows power status probing via public Win32 API.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PowerStatus {
    pub is_laptop: Option<bool>,
    pub ac_line_online: Option<bool>,
    pub battery_saver_on: Option<bool>,
}

#[cfg(windows)]
pub fn query_power_status() -> Option<PowerStatus> {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    let mut status = SYSTEM_POWER_STATUS {
        ACLineStatus: 0,
        BatteryFlag: 0,
        BatteryLifePercent: 0,
        SystemStatusFlag: 0,
        BatteryLifeTime: 0,
        BatteryFullLifeTime: 0,
    };

    // SAFETY: `status` is initialized and stays alive on the stack for the duration
    // of this synchronous Win32 API call, which only writes into the provided struct.
    #[allow(unsafe_code)]
    let ok = unsafe { GetSystemPowerStatus(&mut status) };
    if ok == 0 {
        return None;
    }

    let is_laptop = match status.BatteryFlag {
        128 => Some(false), // No system battery (desktop / AC-only)
        255 => None,        // Unknown battery status
        _ => Some(true),    // Battery present (laptop / portable device)
    };
    let ac_line_online = match status.ACLineStatus {
        0 => Some(false),
        1 => Some(true),
        _ => None,
    };
    let battery_saver_on = Some(status.SystemStatusFlag == 1);

    Some(PowerStatus {
        is_laptop,
        ac_line_online,
        battery_saver_on,
    })
}

#[cfg(windows)]
pub fn detect_is_laptop() -> Option<bool> {
    query_power_status().and_then(|s| s.is_laptop)
}

#[cfg(not(windows))]
pub fn query_power_status() -> Option<PowerStatus> {
    None
}

#[cfg(not(windows))]
pub fn detect_is_laptop() -> Option<bool> {
    None
}
