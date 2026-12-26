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
