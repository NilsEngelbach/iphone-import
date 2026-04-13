use anyhow::Result;
use crate::wpd;

pub struct DeviceInfo {
    pub device_id: String,
    pub friendly_name: String,
}

/// List all WPD devices visible on this machine.
pub fn list_devices() -> Result<Vec<DeviceInfo>> {
    let raw = wpd::enumerate_devices()?;
    Ok(raw
        .into_iter()
        .map(|d| DeviceInfo {
            device_id: d.device_id,
            friendly_name: d.friendly_name,
        })
        .collect())
}
