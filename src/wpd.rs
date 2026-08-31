/// Low-level Windows Portable Devices (WPD/MTP) helpers.
///
/// All WPD calls are COM-based and must be made from a thread that has called
/// CoInitializeEx (done in main).
use anyhow::{Context, Result};
pub use windows::Win32::Devices::PortableDevices::IPortableDeviceContent;
use windows::{
    Win32::Devices::PortableDevices::*,
    Win32::Foundation::PROPERTYKEY,
    Win32::System::Com::*,
    Win32::System::Com::StructuredStorage::PROPVARIANT,
    Win32::System::Variant::{VT_DATE, VT_FILETIME},
    core::*,
};

// ── Helper: wide string ───────────────────────────────────────────────────────

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

// ── Device enumeration ────────────────────────────────────────────────────────

pub struct DeviceInfo {
    pub device_id: String,
    pub friendly_name: String,
}

pub fn enumerate_devices() -> Result<Vec<DeviceInfo>> {
    unsafe {
        let manager: IPortableDeviceManager =
            CoCreateInstance(&PortableDeviceManager, None, CLSCTX_INPROC_SERVER)
                .context("Failed to create IPortableDeviceManager — is WPD available?")?;

        // First call: get count (pass null ptr to just query count)
        let mut count: u32 = 0;
        manager
            .GetDevices(std::ptr::null_mut(), &mut count)
            .context("GetDevices (count) failed")?;

        if count == 0 {
            return Ok(vec![]);
        }

        // Second call: get IDs
        let mut ids: Vec<PWSTR> = vec![PWSTR::null(); count as usize];
        manager
            .GetDevices(ids.as_mut_ptr(), &mut count)
            .context("GetDevices (ids) failed")?;

        let mut result = Vec::with_capacity(count as usize);

        for id_pwstr in ids.iter().take(count as usize) {
            let id_str = id_pwstr.to_string().unwrap_or_default();

            // Get friendly name length first
            let id_wide = to_wide(&id_str);
            let id_pcwstr = PCWSTR(id_wide.as_ptr());

            let mut name_len: u32 = 0;
            let _ = manager.GetDeviceFriendlyName(id_pcwstr, PWSTR::null(), &mut name_len);

            let friendly_name = if name_len > 0 {
                let mut name_buf: Vec<u16> = vec![0u16; name_len as usize];
                let name_pwstr = PWSTR(name_buf.as_mut_ptr());
                if manager
                    .GetDeviceFriendlyName(id_pcwstr, name_pwstr, &mut name_len)
                    .is_ok()
                {
                    String::from_utf16_lossy(&name_buf[..name_len.saturating_sub(1) as usize])
                } else {
                    id_str.clone()
                }
            } else {
                id_str.clone()
            };

            result.push(DeviceInfo {
                device_id: id_str,
                friendly_name,
            });
        }

        Ok(result)
    }
}

// ── Open a device ─────────────────────────────────────────────────────────────

pub fn open_device(device_id: &str) -> Result<IPortableDevice> {
    unsafe {
        let device: IPortableDevice =
            CoCreateInstance(&PortableDevice, None, CLSCTX_INPROC_SERVER)
                .context("Failed to create IPortableDevice")?;

        let client_info: IPortableDeviceValues =
            CoCreateInstance(&PortableDeviceValues, None, CLSCTX_INPROC_SERVER)
                .context("Failed to create IPortableDeviceValues")?;

        let wide = to_wide(device_id);
        let id_pcwstr = PCWSTR(wide.as_ptr());

        device
            .Open(id_pcwstr, &client_info)
            .context("Failed to open device — is it unlocked and trusted?")?;

        Ok(device)
    }
}

// ── Content / children ────────────────────────────────────────────────────────

pub fn get_content(device: &IPortableDevice) -> Result<IPortableDeviceContent> {
    unsafe { device.Content().context("IPortableDevice::Content failed") }
}

/// List child object IDs under `parent_id`.
pub fn list_children(content: &IPortableDeviceContent, parent_id: &str) -> Result<Vec<String>> {
    unsafe {
        let wide = to_wide(parent_id);
        let parent_pcwstr = PCWSTR(wide.as_ptr());

        let enum_objects: IEnumPortableDeviceObjectIDs = content
            .EnumObjects(0, parent_pcwstr, None)
            .context("EnumObjects failed")?;

        let mut ids = Vec::new();
        loop {
            let mut buf: Vec<PWSTR> = vec![PWSTR::null(); 32];
            let mut fetched: u32 = 0;
            let hr = enum_objects.Next(&mut buf, &mut fetched as *mut u32);
            for i in 0..fetched as usize {
                if !buf[i].is_null() {
                    ids.push(buf[i].to_string().unwrap_or_default());
                }
            }
            if hr.0 == windows::Win32::Foundation::S_FALSE.0 || fetched == 0 {
                break;
            }
            hr.ok().context("IEnumPortableDeviceObjectIDs::Next failed")?;
        }

        Ok(ids)
    }
}

// ── Properties ────────────────────────────────────────────────────────────────

/// Properties we care about for a photo/folder object.
#[derive(Debug, Default)]
pub struct ObjectProperties {
    pub name: Option<String>,
    pub original_filename: Option<String>,
    pub content_type: Option<GUID>,
    pub size: Option<u64>,
    /// Capture / creation time as Windows FILETIME (100-ns intervals since 1601-01-01 UTC)
    pub date_taken: Option<i64>,
}

// WPD property key GUIDs — from PortableDevice.h
// All live in {EF6B490D-5CD8-437A-AFFC-DA8B60EE4A3C}
const WPD_OBJECT_FMTID: GUID = GUID::from_values(
    0xEF6B490D,
    0x5CD8,
    0x437A,
    [0xAF, 0xFC, 0xDA, 0x8B, 0x60, 0xEE, 0x4A, 0x3C],
);

const WPD_OBJECT_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: WPD_OBJECT_FMTID, pid: 4 };
const WPD_OBJECT_ORIGINAL_FILE_NAME: PROPERTYKEY = PROPERTYKEY { fmtid: WPD_OBJECT_FMTID, pid: 12 };
const WPD_OBJECT_SIZE: PROPERTYKEY = PROPERTYKEY { fmtid: WPD_OBJECT_FMTID, pid: 11 };
const WPD_OBJECT_DATE_CREATED: PROPERTYKEY = PROPERTYKEY { fmtid: WPD_OBJECT_FMTID, pid: 18 };
const WPD_OBJECT_DATE_MODIFIED: PROPERTYKEY = PROPERTYKEY { fmtid: WPD_OBJECT_FMTID, pid: 19 };
const WPD_OBJECT_CONTENT_TYPE: PROPERTYKEY = PROPERTYKEY { fmtid: WPD_OBJECT_FMTID, pid: 7 };

/// Cheap helper — fetches only the name/original-filename properties.
/// Use this during tree walks where full properties aren't needed.
pub fn read_name(
    properties: &IPortableDeviceProperties,
    object_id: &str,
) -> Option<String> {
    unsafe {
        let keys: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                .ok()?;
        keys.Add(&WPD_OBJECT_NAME).ok()?;
        keys.Add(&WPD_OBJECT_ORIGINAL_FILE_NAME).ok()?;

        let wide = to_wide(object_id);
        let id_pcwstr = PCWSTR(wide.as_ptr());
        let values = properties.GetValues(id_pcwstr, &keys).ok()?;

        if let Ok(s) = values.GetStringValue(&WPD_OBJECT_NAME) {
            let n = s.to_string().unwrap_or_default();
            if !n.is_empty() { return Some(n); }
        }
        if let Ok(s) = values.GetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) {
            let n = s.to_string().unwrap_or_default();
            if !n.is_empty() { return Some(n); }
        }
        None
    }
}

pub use windows::Win32::Devices::PortableDevices::IPortableDeviceProperties;

pub fn get_properties(content: &IPortableDeviceContent) -> Result<IPortableDeviceProperties> {
    unsafe {
        content.Properties().context("IPortableDeviceContent::Properties failed")
    }
}

pub fn read_properties(
    content: &IPortableDeviceContent,
    object_id: &str,
) -> Result<ObjectProperties> {
    unsafe {
        let properties: IPortableDeviceProperties = content
            .Properties()
            .context("IPortableDeviceContent::Properties failed")?;

        let keys: IPortableDeviceKeyCollection =
            CoCreateInstance(&PortableDeviceKeyCollection, None, CLSCTX_INPROC_SERVER)
                .context("Failed to create IPortableDeviceKeyCollection")?;

        keys.Add(&WPD_OBJECT_NAME)?;
        keys.Add(&WPD_OBJECT_ORIGINAL_FILE_NAME)?;
        keys.Add(&WPD_OBJECT_SIZE)?;
        keys.Add(&WPD_OBJECT_DATE_CREATED)?;
        keys.Add(&WPD_OBJECT_DATE_MODIFIED)?;
        keys.Add(&WPD_OBJECT_CONTENT_TYPE)?;

        let wide = to_wide(object_id);
        let id_pcwstr = PCWSTR(wide.as_ptr());

        let values: IPortableDeviceValues = properties
            .GetValues(id_pcwstr, &keys)
            .context("IPortableDeviceProperties::GetValues failed")?;

        let mut props = ObjectProperties::default();

        if let Ok(s) = values.GetStringValue(&WPD_OBJECT_NAME) {
            props.name = Some(s.to_string().unwrap_or_default());
        }
        if let Ok(s) = values.GetStringValue(&WPD_OBJECT_ORIGINAL_FILE_NAME) {
            props.original_filename = Some(s.to_string().unwrap_or_default());
        }
        if let Ok(v) = values.GetUnsignedLargeIntegerValue(&WPD_OBJECT_SIZE) {
            props.size = Some(v);
        }
        // Try date created, fall back to date modified
        if let Ok(pv) = values.GetValue(&WPD_OBJECT_DATE_CREATED) {
            props.date_taken = propvariant_to_filetime(&pv);
        }
        if props.date_taken.is_none() {
            if let Ok(pv) = values.GetValue(&WPD_OBJECT_DATE_MODIFIED) {
                props.date_taken = propvariant_to_filetime(&pv);
            }
        }
        if let Ok(g) = values.GetGuidValue(&WPD_OBJECT_CONTENT_TYPE) {
            props.content_type = Some(g);
        }

        Ok(props)
    }
}

fn propvariant_to_filetime(pv: &PROPVARIANT) -> Option<i64> {
    unsafe {
        let vt = pv.Anonymous.Anonymous.vt;
        if vt == VT_FILETIME {
            let ft = pv.Anonymous.Anonymous.Anonymous.filetime;
            let v = ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as i64);
            Some(v)
        } else if vt == VT_DATE {
            let date_val = pv.Anonymous.Anonymous.Anonymous.date;
            // OLE date (days since Dec 30 1899) → FILETIME (100-ns since Jan 1 1601)
            // Gap: 109205 days
            let filetime = ((date_val + 109205.0) * 864_000_000_000.0) as i64;
            Some(filetime)
        } else {
            None
        }
    }
}

// ── Content type helpers ──────────────────────────────────────────────────────

// WPD_CONTENT_TYPE_IMAGE {EF2107D5-A52A-4243-A26B-62D4176D7603}
const CONTENT_TYPE_IMAGE: GUID = GUID::from_values(
    0xef2107d5,
    0xa52a,
    0x4243,
    [0xa2, 0x6b, 0x62, 0xd4, 0x17, 0x6d, 0x76, 0x03],
);
// WPD_CONTENT_TYPE_VIDEO {9261B03C-3D78-4519-85E3-02C5E1F50BB9}
const CONTENT_TYPE_VIDEO: GUID = GUID::from_values(
    0x9261B03C,
    0x3D78,
    0x4519,
    [0x85, 0xE3, 0x02, 0xC5, 0xE1, 0xF5, 0x0B, 0xB9],
);

pub fn is_image(guid: &GUID) -> bool {
    *guid == CONTENT_TYPE_IMAGE
}

pub fn is_video(guid: &GUID) -> bool {
    *guid == CONTENT_TYPE_VIDEO
}

// ── File transfer ─────────────────────────────────────────────────────────────

// WPD_RESOURCE_DEFAULT {E81E79BE-34F0-41BF-B53F-F1A06AE87842}, pid 0
const WPD_RESOURCE_DEFAULT: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_values(
        0xE81E79BE,
        0x34F0,
        0x41BF,
        [0xB5, 0x3F, 0xF1, 0xA0, 0x6A, 0xE8, 0x78, 0x42],
    ),
    pid: 0,
};

/// Transfer a device object's data stream to a local file.
pub fn transfer_object(
    content: &IPortableDeviceContent,
    object_id: &str,
    dest_path: &std::path::Path,
) -> Result<u64> {
    use std::io::Write;

    unsafe {
        let resources: IPortableDeviceResources = content
            .Transfer()
            .context("IPortableDeviceContent::Transfer failed")?;

        let wide = to_wide(object_id);
        let id_pcwstr = PCWSTR(wide.as_ptr());

        let mut optimal_buf_size: u32 = 0;
        let mut stream_opt: Option<IStream> = None;
        resources
            .GetStream(
                id_pcwstr,
                &WPD_RESOURCE_DEFAULT,
                STGM_READ.0,
                &mut optimal_buf_size,
                &mut stream_opt,
            )
            .context("IPortableDeviceResources::GetStream failed")?;

        let stream = stream_opt.context("GetStream returned no stream")?;

        let buf_size = optimal_buf_size.max(65536) as usize;
        let mut buf = vec![0u8; buf_size];
        let mut file = std::fs::File::create(dest_path)
            .with_context(|| format!("Cannot create file: {}", dest_path.display()))?;

        let mut total: u64 = 0;
        loop {
            let mut read: u32 = 0;
            let hr = stream.Read(buf.as_mut_ptr() as *mut _, buf_size as u32, Some(&mut read));
            if read > 0 {
                file.write_all(&buf[..read as usize])
                    .context("Write to local file failed")?;
                total += read as u64;
            }
            if hr.0 == windows::Win32::Foundation::S_FALSE.0 || read == 0 {
                break;
            }
            hr.ok().context("IStream::Read failed")?;
        }

        Ok(total)
    }
}
