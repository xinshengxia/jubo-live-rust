use std::{
    fs, io,
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    path::Path,
    process::Child,
};
use windows::Win32::{
    Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender},
    System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize,
    },
};
use windows_sys::Win32::{
    Foundation::WAIT_TIMEOUT,
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

fn default_endpoint(enumerator: &IMMDeviceEnumerator) -> Option<String> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia) }.ok()?;
    let id = unsafe { device.GetId() }.ok()?;
    let result = unsafe { id.to_string() }.ok();
    unsafe { CoTaskMemFree(Some(id.0.cast())) };
    result
}

/// Only pin active endpoints. Unplugged devices fall back to the user's
/// ordinary audio route for this launch, without changing the saved choice.
#[cfg(feature = "gui")]
pub(crate) fn endpoint_active(device: &str) -> bool {
    use windows::Win32::Media::Audio::DEVICE_STATE_ACTIVE;
    if !crate::core::room_profiles::valid_wasapi_id(device)
        || unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err()
    {
        return false;
    }
    let active = (|| -> Option<bool> {
        let enumerator = unsafe {
            CoCreateInstance::<_, IMMDeviceEnumerator>(
                &MMDeviceEnumerator,
                None,
                CLSCTX_INPROC_SERVER,
            )
        }
        .ok()?;
        let devices =
            unsafe { enumerator.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE) }.ok()?;
        let requested = device.strip_prefix("wasapi/")?;
        for index in 0..unsafe { devices.GetCount() }.ok()? {
            let Ok(endpoint) = (unsafe { devices.Item(index) }) else {
                continue;
            };
            let Ok(id) = (unsafe { endpoint.GetId() }) else {
                continue;
            };
            let name = unsafe { id.to_string() }.ok();
            unsafe { CoTaskMemFree(Some(id.0.cast())) };
            if let Some(actual) = name.as_deref().and_then(|s| s.rsplit('.').next())
                && actual.eq_ignore_ascii_case(requested)
            {
                return Some(true);
            }
        }
        Some(false)
    })();
    unsafe { CoUninitialize() };
    active.unwrap_or(false)
}

pub(super) fn start(
    player: &Child,
    state: &Path,
    control: crate::playback::PlaybackControl,
) -> io::Result<()> {
    let pid = player.id();
    let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if handle.is_null() {
        return Err(io::Error::last_os_error());
    }
    let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
    let mut path = state.as_os_str().to_owned();
    path.push(".audio-route");
    let marker = std::path::PathBuf::from(path);
    std::thread::Builder::new()
        .name("mpv-audio-route".into())
        .spawn(move || {
            if unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_err() {
                return;
            }
            let enumerator = unsafe {
                CoCreateInstance::<_, IMMDeviceEnumerator>(
                    &MMDeviceEnumerator,
                    None,
                    CLSCTX_INPROC_SERVER,
                )
            };
            if let Ok(enumerator) = enumerator {
                let mut previous = default_endpoint(&enumerator);
                let mut sequence = 0;
                while unsafe { WaitForSingleObject(handle.as_raw_handle(), 500) } == WAIT_TIMEOUT {
                    if control.has_finished()
                        || control.is_stop_requested()
                        || control.is_start_cancelled()
                    {
                        break;
                    }
                    let current = default_endpoint(&enumerator);
                    if previous == current {
                        continue;
                    }
                    if current.is_some() {
                        sequence += 1;
                        if fs::write(&marker, format!("{pid} {sequence}\n")).is_err() {
                            continue;
                        }
                    }
                    previous = current;
                }
            }
            unsafe { CoUninitialize() };
            let _ = fs::remove_file(marker);
        })?;
    Ok(())
}
