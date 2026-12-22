#![cfg(feature = "audio-device")]

//! Platform audio device I/O (cpal: PipeWire/ALSA on Linux, WASAPI,
//! CoreAudio, etc.). We don't build streams here — we only discover
//! devices and sane configs. Stream construction with our exact
//! callback model lives in the client pipeline (Phase 3e).

use cpal::traits::{DeviceTrait, HostTrait};

use crate::error::Error;

/// Human-readable list of (input devices, output devices) on the
/// default host.
pub fn list_devices() -> Result<(Vec<String>, Vec<String>), Error> {
    let host = cpal::default_host();

    let inputs = host
        .input_devices()
        .map_err(|e| Error::AudioDevice(e.to_string()))?
        .filter_map(|d| d.name().ok())
        .collect();

    let outputs = host
        .output_devices()
        .map_err(|e| Error::AudioDevice(e.to_string()))?
        .filter_map(|d| d.name().ok())
        .collect();

    Ok((inputs, outputs))
}

/// Resolve a saved input device by its cpal name, falling back to the
/// system default when the name is empty or has disappeared since it was
/// chosen. A missing saved device must not make the user unable to join
/// voice; the fallback is announced in the log.
pub fn input_device(name: Option<&str>) -> Result<cpal::Device, Error> {
    let host = cpal::default_host();
    if let Some(want) = name.filter(|name| !name.is_empty()) {
        let devices = host
            .input_devices()
            .map_err(|e| Error::AudioDevice(e.to_string()))?;
        if let Some(device) = devices
            .into_iter()
            .find(|d| d.name().map(|name| name == want).unwrap_or(false))
        {
            return Ok(device);
        }
        eprintln!("parley: input device \"{want}\" is unavailable; using the system default");
    }
    host.default_input_device()
        .ok_or_else(|| Error::AudioDevice("no default input device".into()))
}

/// Resolve a saved output device by name, with the same fallback rule as
/// [`input_device`].
pub fn output_device(name: Option<&str>) -> Result<cpal::Device, Error> {
    let host = cpal::default_host();
    if let Some(want) = name.filter(|name| !name.is_empty()) {
        let devices = host
            .output_devices()
            .map_err(|e| Error::AudioDevice(e.to_string()))?;
        if let Some(device) = devices
            .into_iter()
            .find(|d| d.name().map(|name| name == want).unwrap_or(false))
        {
            return Ok(device);
        }
        eprintln!("parley: output device \"{want}\" is unavailable; using the system default");
    }
    host.default_output_device()
        .ok_or_else(|| Error::AudioDevice("no default output device".into()))
}

/// The default input device and a supported config, resampled
/// conceptually to 48 kHz mono by the pipeline (cpal gives us whatever
/// the device wants; conversion happens in the callback later).
pub fn default_input_config() -> Result<(String, cpal::SupportedStreamConfig), Error> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| Error::AudioDevice("no default input device".into()))?;
    let name = device
        .name()
        .map_err(|e| Error::AudioDevice(e.to_string()))?;
    let config = device
        .default_input_config()
        .map_err(|e| Error::AudioDevice(e.to_string()))?;
    Ok((name, config))
}

/// The default output device and a supported config.
pub fn default_output_config() -> Result<(String, cpal::SupportedStreamConfig), Error> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| Error::AudioDevice("no default output device".into()))?;
    let name = device
        .name()
        .map_err(|e| Error::AudioDevice(e.to_string()))?;
    let config = device
        .default_output_config()
        .map_err(|e| Error::AudioDevice(e.to_string()))?;
    Ok((name, config))
}

/// All device streams open here: Opus is 48 kHz and this machine's PipeWire
/// graph is 48k-only, so nothing resamples anywhere.
pub const PREFERRED_RATE: u32 = 48_000;

fn preferred_from(
    default: cpal::SupportedStreamConfig,
    ranges: &[cpal::SupportedStreamConfigRange],
    direction: &str,
) -> cpal::SupportedStreamConfig {
    let covers = |r: &cpal::SupportedStreamConfigRange| {
        r.channels() > 0
            && r.min_sample_rate().0 <= PREFERRED_RATE
            && r.max_sample_rate().0 >= PREFERRED_RATE
    };
    // Prefer the default channel count so mono/stereo layout is unchanged.
    // Some devices only expose 48 kHz at another channel count (for
    // example a mono headset or a stereo-only 44.1 kHz default); using
    // that range is better than refusing to start voice. The callback
    // code downmixes/duplicates any channel count, and the stream builds
    // as f32 regardless of the default's advertised sample format.
    let chosen = ranges
        .iter()
        .find(|r| r.channels() == default.channels() && covers(r))
        .or_else(|| ranges.iter().find(|r| covers(r)));
    if let Some(range) = chosen {
        let channels = range.channels();
        if channels != default.channels() {
            eprintln!(
                "parley: {} default is {} ch, using {} ch at {} Hz",
                direction,
                default.channels(),
                channels,
                PREFERRED_RATE
            );
        }
        return cpal::SupportedStreamConfig::new(
            channels,
            cpal::SampleRate(PREFERRED_RATE),
            *default.buffer_size(),
            default.sample_format(),
        );
    }
    eprintln!(
        "parley: no {} Hz {} config (default {} Hz, {} ch); reported ranges (ch, min Hz, max Hz, fmt): {:?}",
        PREFERRED_RATE,
        direction,
        default.sample_rate().0,
        default.channels(),
        ranges
            .iter()
            .map(|r| (
                r.channels(),
                r.min_sample_rate().0,
                r.max_sample_rate().0,
                r.sample_format()
            ))
            .collect::<Vec<_>>(),
    );
    default
}

/// Default output config with the rate bumped to PREFERRED_RATE when a
/// reported range covers it; untouched default otherwise.
pub fn preferred_output_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, cpal::DefaultStreamConfigError> {
    let default = device.default_output_config()?;
    let ranges = match device.supported_output_configs() {
        Ok(ranges) => ranges.collect(),
        Err(e) => {
            eprintln!("parley: output config enumeration failed: {e}");
            Vec::new()
        }
    };
    Ok(preferred_from(default, &ranges, "output"))
}

/// Same for capture.
pub fn preferred_input_config(
    device: &cpal::Device,
) -> Result<cpal::SupportedStreamConfig, cpal::DefaultStreamConfigError> {
    let default = device.default_input_config()?;
    let ranges = match device.supported_input_configs() {
        Ok(ranges) => ranges.collect(),
        Err(e) => {
            eprintln!("parley: input config enumeration failed: {e}");
            Vec::new()
        }
    };
    Ok(preferred_from(default, &ranges, "input"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// These tests touch real hardware — only meaningful on a desktop
    /// session, and they break headless CI. Gated behind PARLEY_AUDIO=1.
    fn hardware_enabled() -> bool {
        std::env::var("PARLEY_AUDIO")
            .map(|v| v == "1")
            .unwrap_or(false)
    }

    #[test]
    fn preferred_from_finds_48k_at_another_channel_count() {
        let default = cpal::SupportedStreamConfig::new(
            2,
            cpal::SampleRate(44_100),
            cpal::SupportedBufferSize::Unknown,
            cpal::SampleFormat::F32,
        );
        let ranges = [
            cpal::SupportedStreamConfigRange::new(
                1,
                cpal::SampleRate(44_100),
                cpal::SampleRate(44_100),
                cpal::SupportedBufferSize::Unknown,
                cpal::SampleFormat::F32,
            ),
            cpal::SupportedStreamConfigRange::new(
                1,
                cpal::SampleRate(16_000),
                cpal::SampleRate(48_000),
                cpal::SupportedBufferSize::Unknown,
                cpal::SampleFormat::I16,
            ),
        ];
        let picked = preferred_from(default, &ranges, "output");
        assert_eq!(picked.sample_rate().0, PREFERRED_RATE);
        assert_eq!(picked.channels(), 1);
    }

    #[test]
    fn preferred_from_keeps_same_channels_when_available() {
        let default = cpal::SupportedStreamConfig::new(
            2,
            cpal::SampleRate(44_100),
            cpal::SupportedBufferSize::Unknown,
            cpal::SampleFormat::F32,
        );
        let ranges = [
            cpal::SupportedStreamConfigRange::new(
                1,
                cpal::SampleRate(16_000),
                cpal::SampleRate(48_000),
                cpal::SupportedBufferSize::Unknown,
                cpal::SampleFormat::F32,
            ),
            cpal::SupportedStreamConfigRange::new(
                2,
                cpal::SampleRate(16_000),
                cpal::SampleRate(48_000),
                cpal::SupportedBufferSize::Unknown,
                cpal::SampleFormat::F32,
            ),
        ];
        let picked = preferred_from(default, &ranges, "output");
        assert_eq!(picked.sample_rate().0, PREFERRED_RATE);
        assert_eq!(picked.channels(), 2);
    }

    #[test]
    fn lists_devices_when_hardware_enabled() {
        if !hardware_enabled() {
            eprintln!("skipping (set PARLEY_AUDIO=1 to enable)");
            return;
        }
        let (inputs, outputs) = list_devices().unwrap();
        eprintln!("inputs:  {inputs:?}");
        eprintln!("outputs: {outputs:?}");
        assert!(
            !outputs.is_empty(),
            "a machine running this test has audio output"
        );
    }

    #[test]
    fn default_configs_when_hardware_enabled() {
        if !hardware_enabled() {
            eprintln!("skipping (set PARLEY_AUDIO=1 to enable)");
            return;
        }
        if let Ok((name, config)) = default_input_config() {
            eprintln!("input:  {name} {:?}", config);
        } else {
            eprintln!("no input device (headless server?) — fine");
        }
        let (name, config) = default_output_config().unwrap();
        eprintln!("output: {name} {:?}", config);
    }
}
