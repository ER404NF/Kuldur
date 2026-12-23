//! Windows: records what the speakers play (WASAPI loopback) or what the
//! microphone hears. Windows itself converts it to 16 kHz mono.

use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

use windows::{
    Win32::{
        Media::Audio::{
            AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
            AUDCLNT_STREAMFLAGS_LOOPBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, DEVICE_STATE_ACTIVE, EDataFlow,
            Endpoints::IAudioMeterInformation, IAudioCaptureClient, IAudioClient, IMMDevice, IMMDeviceEnumerator,
            MMDeviceEnumerator, WAVE_FORMAT_PCM, WAVEFORMATEX, eCapture, eConsole, eRender,
        },
        System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    },
    core::Result,
};

use super::{
    cut::RATE,
    listen::{Ears, Source},
};

/// Anything above this at the speakers may reach the microphone.
const AUDIBLE: f32 = 0.001;
const CHECK_DEVICES: Duration = Duration::from_secs(2);

pub struct Native;

struct Com;
impl Com {
    fn new() -> Result<Self> {
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok()?;
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe { CoUninitialize() };
    }
}

/// Loudness of everything the computer plays, on every speaker and headset.
/// This reads a level only; no sound is recorded for it.
struct Meters(Option<Vec<IAudioMeterInformation>>);

impl Meters {
    fn new(devices: &IMMDeviceEnumerator) -> Self {
        let find = || unsafe {
            let all = devices.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)?;
            (0..all.GetCount()?).map(|i| all.Item(i)?.Activate(CLSCTX_ALL, None)).collect::<Result<Vec<_>>>()
        };
        Self(find().ok())
    }
    /// Not knowing counts as playing, so nothing is taken for the owner's words by mistake.
    fn playing(&self) -> bool {
        self.0.as_ref().is_none_or(|all| all.iter().any(|m| unsafe { m.GetPeakValue() }.map_or(true, |peak| peak > AUDIBLE)))
    }
}

fn id(device: &IMMDevice) -> Option<String> {
    unsafe {
        let text = device.GetId().ok()?;
        let id = text.to_string().ok();
        CoTaskMemFree(Some(text.0.cast()));
        id
    }
}

fn flow(source: Source) -> EDataFlow {
    if source == Source::Computer { eRender } else { eCapture }
}

/// Runs until told to stop, or until Windows switches to another device.
fn record(source: Source, stop: &AtomicBool, sink: &mut dyn FnMut(&[i16], bool)) -> Result<()> {
    let _com = Com::new()?;
    unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(flow(source), eConsole)?;
        let name = id(&device);
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let format = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_PCM as u16,
            nChannels: 1,
            nSamplesPerSec: RATE as u32,
            nAvgBytesPerSec: RATE as u32 * 2,
            nBlockAlign: 2,
            wBitsPerSample: 16,
            cbSize: 0,
        };
        let mut flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        if source == Source::Computer {
            flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
        }
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &format, None)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let mut meters = Meters::new(&devices);
        let started = Instant::now();
        let mut checked = started;
        let mut given = 0usize;
        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            if checked.elapsed() > CHECK_DEVICES {
                checked = Instant::now();
                let now = devices.GetDefaultAudioEndpoint(flow(source), eConsole)?;
                if id(&now) != name {
                    break;
                }
                meters = Meters::new(&devices);
            }
            let playing = source == Source::Microphone && meters.playing();
            while capture.GetNextPacketSize()? > 0 {
                let (mut data, mut frames, mut state) = (std::ptr::null_mut(), 0u32, 0u32);
                capture.GetBuffer(&mut data, &mut frames, &mut state, None, None)?;
                if state & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                    sink(&vec![0; frames as usize], playing);
                } else {
                    sink(std::slice::from_raw_parts(data.cast::<i16>(), frames as usize), playing);
                }
                capture.ReleaseBuffer(frames)?;
                given += frames as usize;
            }
            // Windows sends nothing while nothing plays; the pause must still be noticed.
            let due = (started.elapsed().as_millis() as usize * RATE / 1000).saturating_sub(RATE / 10);
            if given < due {
                sink(&vec![0; due - given], playing);
                given = due;
            }
        }
        let _ = client.Stop();
    }
    Ok(())
}

impl Ears for Native {
    fn listen(&self, source: Source, stop: &AtomicBool, sink: &mut dyn FnMut(&[i16], bool)) -> std::result::Result<(), String> {
        let mut failures = 0;
        while !stop.load(Ordering::Relaxed) {
            let started = Instant::now();
            if let Err(error) = record(source, stop, sink) {
                failures = if started.elapsed() > Duration::from_secs(30) { 1 } else { failures + 1 };
                if failures >= 3 {
                    return Err(match source {
                        Source::Computer => format!("Windows does not let Kuldur hear the computer's sound: {}", error.message()),
                        Source::Microphone => format!("the microphone cannot be used: {}. Check that one is connected and allowed in Windows Settings > Privacy > Microphone", error.message()),
                    });
                }
                std::thread::sleep(Duration::from_millis(500));
            }
        }
        Ok(())
    }
}
