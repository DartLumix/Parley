//! Camera share (Linux): V4L2 capture feeding the SAME encoder path as a
//! screen share.
//!
//! A camera is not a portal source, so this module skips `ashpd` and the
//! PipeWire graph entirely: it opens the first capture-capable
//! `/dev/videoN`, negotiates a raw pixel format, converts each frame to
//! tightly packed BGRA, and hands it to `ToEncoder` exactly like the portal
//! callback does. Everything downstream — pacing, the pace governor,
//! bitrate ladder, preview, keyframe pokes and the wire format — is shared,
//! so a viewer cannot tell a camera tile from a screen tile (which is the
//! point: one stream per sender, no second protocol).
//!
//! Device discovery does not assume `/dev/video0..7`: it lists every
//! `/sys/class/video4linux/video*` node (plus `/dev/video*`), so cameras
//! whose nodes are not contiguous or sit above index 7 are found, and
//! virtual cameras such as v4l2loopback work. The capture-capability check
//! reads the raw `VIDIOC_QUERYCAP` flags and follows the V4L2 rule: use
//! `device_caps` only when `V4L2_CAP_DEVICE_CAPS` is set, otherwise use
//! `capabilities`. (The v4l crate 0.14 reads `device_caps` only, which
//! makes legacy drivers look like they have no capabilities at all.)
//!
//! YUYV is tried first on every camera, exactly as before. If no camera
//! offers YUYV, other common raw formats are tried with built-in
//! converters: UYVY, YVYU, VYUY, NV12, NV21, YU12/I420, YV12, RGB24,
//! BGR24 and GREY. MJPEG-only cameras are rejected with a clear error that
//! names the formats the device offered, rather than showing a black tile.
//! 1280x720 is tried first, then 960x540 and 640x480, then the sizes the
//! driver reports through `VIDIOC_ENUM_FRAMESIZES`.
//!
//! Stop is a flag checked around a 500 ms V4L2 poll timeout. Startup gets
//! a longer grace period (some cameras and virtual devices need a few
//! seconds to deliver the first frame), and after frames arrive a missed
//! poll is tolerated for two seconds before the share ends. The supervisor
//! joins the capture and encoder threads before reporting `ShareEvent::Ended`,
//! the same ordering rule the screen path uses.

use std::collections::{BTreeSet, HashSet};
use std::io::ErrorKind;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::SyncSender;
use std::time::{Duration, Instant};

use v4l::buffer::Type;
use v4l::capability::Flags;
use v4l::format::{Format, FourCC};
use v4l::framesize::FrameSizeEnum;
use v4l::io::traits::CaptureStream;
use v4l::prelude::{Device, MmapStream};
use v4l::video::Capture;

use super::{
    CameraOverlay, PreviewSink, ShareController, ShareControls, ShareHandle, ShareOptions,
    ToEncoder, encoder_thread,
};
use crate::ShareEvent;

/// The camera runs at a fixed 30 fps; the encoder's own profile and the
/// dialog's cap still lower what is actually sent.
const CAMERA_FPS: f64 = 30.0;

/// Preferred capture modes, best first. The encoder downscales from here
/// if the dialog asked for a smaller stream.
const MODES: [(u32, u32); 3] = [(1280, 720), (960, 540), (640, 480)];

/// Additional modes tried after `MODES` and the driver's own frame sizes.
const EXTRA_MODES: [(u32, u32); 7] = [
    (1920, 1080),
    (1024, 768),
    (800, 600),
    (640, 360),
    (320, 240),
    (160, 120),
    (160, 90),
];

/// How long a freshly opened camera may take to deliver its first frame.
const STARTUP_GRACE: Duration = Duration::from_secs(8);

/// How long a camera that already delivered frames may go silent before
/// the share ends (or the overlay is removed).
const NO_FRAME_TIMEOUT: Duration = Duration::from_secs(2);

/// A raw V4L2 pixel format with a built-in BGRA converter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PixelFormat {
    Yuyv,
    Uyvy,
    Yvyu,
    Vyuy,
    Nv12,
    Nv21,
    I420,
    Yv12,
    Rgb24,
    Bgr24,
    Grey,
}

impl PixelFormat {
    /// Preference order. YUYV is handled in its own first pass, then the
    /// rest in this order.
    const PREFERRED: [Self; 11] = [
        Self::Yuyv,
        Self::Uyvy,
        Self::Yvyu,
        Self::Vyuy,
        Self::Nv12,
        Self::Nv21,
        Self::I420,
        Self::Yv12,
        Self::Rgb24,
        Self::Bgr24,
        Self::Grey,
    ];

    fn from_fourcc(fourcc: FourCC) -> Option<Self> {
        let Ok(name) = fourcc.str() else {
            return None;
        };
        Some(match name {
            "YUYV" => Self::Yuyv,
            "UYVY" => Self::Uyvy,
            "YVYU" => Self::Yvyu,
            "VYUY" => Self::Vyuy,
            "NV12" => Self::Nv12,
            "NV21" => Self::Nv21,
            "YU12" | "I420" => Self::I420,
            "YV12" => Self::Yv12,
            "RGB3" => Self::Rgb24,
            "BGR3" => Self::Bgr24,
            "GREY" => Self::Grey,
            _ => return None,
        })
    }

    const fn fourcc(self) -> &'static [u8; 4] {
        match self {
            Self::Yuyv => b"YUYV",
            Self::Uyvy => b"UYVY",
            Self::Yvyu => b"YVYU",
            Self::Vyuy => b"VYUY",
            Self::Nv12 => b"NV12",
            Self::Nv21 => b"NV21",
            Self::I420 => b"YU12",
            Self::Yv12 => b"YV12",
            Self::Rgb24 => b"RGB3",
            Self::Bgr24 => b"BGR3",
            Self::Grey => b"GREY",
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Yuyv => "YUYV",
            Self::Uyvy => "UYVY",
            Self::Yvyu => "YVYU",
            Self::Vyuy => "VYUY",
            Self::Nv12 => "NV12",
            Self::Nv21 => "NV21",
            Self::I420 => "YU12",
            Self::Yv12 => "YV12",
            Self::Rgb24 => "RGB3",
            Self::Bgr24 => "BGR3",
            Self::Grey => "GREY",
        }
    }

    /// Minimum bytes per row for this format at `width` pixels.
    fn row_bytes(self, width: usize) -> usize {
        match self {
            Self::Yuyv | Self::Uyvy | Self::Yvyu | Self::Vyuy => width.saturating_mul(2),
            Self::Rgb24 | Self::Bgr24 => width.saturating_mul(3),
            _ => width,
        }
    }
}

struct OpenedCamera {
    dev: Device,
    format: Format,
    pixel_format: PixelFormat,
    card: String,
}

struct CameraCandidate {
    index: usize,
    card: String,
    formats: Vec<PixelFormat>,
}

/// Parse a sysfs or `/dev` video node name (`video0`, `video12`, ...).
fn parse_video_node(name: &str) -> Option<usize> {
    let digits = name.strip_prefix("video")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Every video node the system knows about. `/sys/class/video4linux` is
/// the authoritative list (it includes high indices and virtual devices);
/// `/dev/video*` is added in case sysfs is not mounted.
fn video_device_indices() -> Vec<usize> {
    let mut indices = BTreeSet::new();
    for dir in ["/sys/class/video4linux", "/dev"] {
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                if let Some(index) = name.to_str().and_then(parse_video_node) {
                    indices.insert(index);
                }
            }
        }
    }
    if indices.is_empty() {
        indices.extend(0..8);
    }
    indices.into_iter().collect()
}

/// Effective capability flags. The v4l crate's `query_caps()` only reads
/// `device_caps`, so a legacy driver that leaves `device_caps` zero looks
/// like it has no capture capability. Query the raw ioctl and apply the
/// V4L2 rule, falling back to the crate's flags if the ioctl fails.
fn capture_flags(dev: &Device, fallback: &v4l::capability::Capabilities) -> Flags {
    unsafe {
        let mut cap: v4l::v4l_sys::v4l2_capability = std::mem::zeroed();
        if v4l::v4l2::ioctl(
            dev.handle().fd(),
            v4l::v4l2::vidioc::VIDIOC_QUERYCAP,
            &mut cap as *mut _ as *mut std::os::raw::c_void,
        )
        .is_ok()
        {
            let raw = if cap.capabilities & Flags::DEVICE_CAPS.bits() != 0 {
                cap.device_caps
            } else {
                cap.capabilities
            };
            return Flags::from(raw);
        }
    }
    fallback.capabilities
}

fn enumerate_cameras() -> (Vec<CameraCandidate>, Vec<String>) {
    let mut candidates = Vec::new();
    let mut notes = Vec::new();
    for index in video_device_indices() {
        let dev = match Device::new(index) {
            Ok(dev) => dev,
            Err(e) => {
                notes.push(format!("/dev/video{index}: {e}"));
                continue;
            }
        };
        let caps = match dev.query_caps() {
            Ok(caps) => caps,
            Err(e) => {
                notes.push(format!("/dev/video{index}: {e}"));
                continue;
            }
        };
        let flags = capture_flags(&dev, &caps);
        // Metadata/ISP/output nodes advertise something else. Empty flags
        // are treated as unknown and probed: some odd drivers leave both
        // capability fields empty until S_FMT.
        if !flags.is_empty() && !flags.contains(Flags::VIDEO_CAPTURE | Flags::STREAMING) {
            notes.push(format!(
                "/dev/video{index} ({}): not a capture streaming node",
                caps.card
            ));
            continue;
        }
        let listed: Vec<FourCC> = dev
            .enum_formats()
            .unwrap_or_default()
            .into_iter()
            .map(|f| f.fourcc)
            .collect();
        let formats: Vec<PixelFormat> = if listed.is_empty() {
            PixelFormat::PREFERRED.to_vec()
        } else {
            PixelFormat::PREFERRED
                .iter()
                .copied()
                .filter(|format| {
                    listed
                        .iter()
                        .any(|fourcc| PixelFormat::from_fourcc(*fourcc) == Some(*format))
                })
                .collect()
        };
        if formats.is_empty() {
            let offered = listed
                .iter()
                .map(|fourcc| fourcc.str().unwrap_or("????"))
                .collect::<Vec<_>>()
                .join(", ");
            notes.push(format!(
                "/dev/video{index} ({}): no supported pixel format (offers {offered})",
                caps.card
            ));
            continue;
        }
        candidates.push(CameraCandidate {
            index,
            card: caps.card,
            formats,
        });
    }
    (candidates, notes)
}

/// Candidate modes for one format: the three preferred modes, then the
/// driver's own discrete sizes (closest to 720p first), then extras.
fn modes_for(dev: &Device, format: PixelFormat) -> Vec<(u32, u32)> {
    let mut modes = Vec::from(MODES);
    if let Ok(sizes) = dev.enum_framesizes(FourCC::new(format.fourcc())) {
        let mut extra = Vec::new();
        for size in sizes {
            if let FrameSizeEnum::Discrete(discrete) = size.size
                && discrete.width >= 160
                && discrete.height >= 120
            {
                extra.push((discrete.width, discrete.height));
            }
        }
        extra.sort_by_key(|(w, h)| (i64::from(*w) * i64::from(*h) - 1280 * 720).abs());
        modes.extend(extra);
    }
    modes.extend_from_slice(&EXTRA_MODES);
    let mut seen = HashSet::new();
    modes.retain(|mode| seen.insert(*mode));
    modes
}

/// Open one node and negotiate `format` at the best accepted size. The
/// actual format reported by the driver is returned: a driver may answer
/// with a different supported raw format, and the matching converter is
/// then used.
fn try_format(
    index: usize,
    format: PixelFormat,
    modes: &[(u32, u32)],
) -> Result<(Device, Format, PixelFormat), String> {
    let dev = Device::new(index).map_err(|e| format!("/dev/video{index}: {e}"))?;
    let mut last = format!("/dev/video{index}: no {} mode accepted", format.name());
    for &(width, height) in modes {
        let wanted = Format::new(width, height, FourCC::new(format.fourcc()));
        match dev.set_format(&wanted) {
            Ok(applied) => {
                let Some(actual) = PixelFormat::from_fourcc(applied.fourcc) else {
                    last = format!(
                        "/dev/video{index}: driver answered unsupported format {} for {} at {width}x{height}",
                        applied.fourcc,
                        format.name()
                    );
                    continue;
                };
                if applied.width == 0 || applied.height == 0 {
                    last = format!(
                        "/dev/video{index}: driver answered empty size for {} at {width}x{height}",
                        format.name()
                    );
                    continue;
                }
                // Best-effort: a driver that rejects the interval still
                // streams at its own rate, and the encoder paces anyway.
                let _ = dev.set_params(&v4l::video::capture::Parameters::with_fps(
                    CAMERA_FPS as u32,
                ));
                return Ok((dev, applied, actual));
            }
            Err(e) => {
                last = format!(
                    "/dev/video{index}: {} at {width}x{height}: {e}",
                    format.name()
                );
            }
        }
    }
    Err(last)
}

/// Open the first usable camera. YUYV is tried on every camera first so
/// the long-standing path is unchanged; other raw formats are a fallback.
fn open_camera() -> Result<OpenedCamera, String> {
    let (candidates, mut notes) = enumerate_cameras();
    if candidates.is_empty() {
        return Err(if notes.is_empty() {
            "no camera found (no /dev/video* device nodes exist)".to_string()
        } else {
            format!("no usable camera: {}", notes.join("; "))
        });
    }
    for format in std::iter::once(PixelFormat::Yuyv).chain(
        PixelFormat::PREFERRED
            .into_iter()
            .filter(|f| *f != PixelFormat::Yuyv),
    ) {
        for candidate in &candidates {
            if !candidate.formats.contains(&format) {
                continue;
            }
            let modes = match Device::new(candidate.index) {
                Ok(dev) => modes_for(&dev, format),
                Err(e) => {
                    notes.push(format!("/dev/video{}: {e}", candidate.index));
                    continue;
                }
            };
            match try_format(candidate.index, format, &modes) {
                Ok((dev, applied, actual)) => {
                    let card = if candidate.card.is_empty() {
                        format!("video{}", candidate.index)
                    } else {
                        candidate.card.clone()
                    };
                    return Ok(OpenedCamera {
                        dev,
                        format: applied,
                        pixel_format: actual,
                        card,
                    });
                }
                Err(note) => {
                    if !notes.contains(&note) {
                        notes.push(note);
                    }
                }
            }
        }
    }
    Err(format!("no usable camera: {}", notes.join("; ")))
}

#[inline]
fn write_pixel(dst: &mut [u8], out: usize, y: i32, u: i32, v: i32) {
    let y = (y - 16).max(0);
    let r = ((298 * y + 409 * v + 128) >> 8).clamp(0, 255) as u8;
    let g = ((298 * y - 100 * u - 208 * v + 128) >> 8).clamp(0, 255) as u8;
    let b = ((298 * y + 516 * u + 128) >> 8).clamp(0, 255) as u8;
    dst[out] = b;
    dst[out + 1] = g;
    dst[out + 2] = r;
    dst[out + 3] = 255;
}

/// Packed 4:2:2 (two pixels per four bytes) to tightly packed BGRA.
/// `order` names the byte positions of Y0, U, Y1 and V in each group.
fn yuv422_to_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    dst: &mut [u8],
    order: [usize; 4],
) -> bool {
    if width == 0 || height == 0 || !width.is_multiple_of(2) {
        return false;
    }
    let row_bytes = match width.checked_mul(2) {
        Some(n) => n,
        None => return false,
    };
    let stride = stride.max(row_bytes);
    let Some(need_src) = stride
        .checked_mul(height - 1)
        .and_then(|n| n.checked_add(row_bytes))
    else {
        return false;
    };
    let Some(need_dst) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if src.len() < need_src || dst.len() < need_dst {
        return false;
    }
    let [y0_index, u_index, y1_index, v_index] = order;
    let mut out = 0usize;
    for row in 0..height {
        let start = row * stride;
        let row_src = &src[start..start + row_bytes];
        for pair in row_src.as_chunks::<4>().0 {
            let y0 = i32::from(pair[y0_index]);
            let u = i32::from(pair[u_index]) - 128;
            let y1 = i32::from(pair[y1_index]);
            let v = i32::from(pair[v_index]) - 128;
            write_pixel(dst, out, y0, u, v);
            write_pixel(dst, out + 4, y1, u, v);
            out += 8;
        }
    }
    true
}

/// One YUYV frame (row stride included) to tightly packed BGRA.
///
/// Integer BT.601 limited-range conversion: `(298·C + 409·E) >> 8` etc.,
/// with C = Y-16 and E = V-128; the `>> 8` form is the usual fast
/// approximation and is accurate to a code value. Returns false when the
/// buffer is shorter than the negotiated mode.
fn yuyv_to_bgra(src: &[u8], width: usize, height: usize, stride: usize, dst: &mut [u8]) -> bool {
    yuv422_to_bgra(src, width, height, stride, dst, [0, 1, 2, 3])
}

/// Semi-planar 4:2:0 (NV12/NV21): a Y plane followed by one interleaved
/// chroma plane at the same row stride.
fn yuv420_semiplanar_to_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    dst: &mut [u8],
    swap_uv: bool,
) -> bool {
    if width == 0 || height == 0 || !width.is_multiple_of(2) {
        return false;
    }
    let stride = stride.max(width);
    let Some(need_dst) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if dst.len() < need_dst {
        return false;
    }
    let Some(y_plane) = stride.checked_mul(height) else {
        return false;
    };
    let chroma_height = height.div_ceil(2);
    let Some(need_src) = stride
        .checked_mul(chroma_height - 1)
        .and_then(|n| y_plane.checked_add(n))
        .and_then(|n| n.checked_add(width))
    else {
        return false;
    };
    if src.len() < need_src {
        return false;
    }
    for y in 0..height {
        let y_row = y * stride;
        let uv_row = y_plane + (y / 2) * stride;
        for x in (0..width).step_by(2) {
            let y0 = i32::from(src[y_row + x]);
            let y1 = i32::from(src[y_row + x + 1]);
            let (u, v) = if swap_uv {
                (
                    i32::from(src[uv_row + x + 1]) - 128,
                    i32::from(src[uv_row + x]) - 128,
                )
            } else {
                (
                    i32::from(src[uv_row + x]) - 128,
                    i32::from(src[uv_row + x + 1]) - 128,
                )
            };
            let out = (y * width + x) * 4;
            write_pixel(dst, out, y0, u, v);
            write_pixel(dst, out + 4, y1, u, v);
        }
    }
    true
}

/// Planar 4:2:0 (YU12/I420 or YV12): a Y plane followed by two half-size
/// chroma planes. `vu_order` is true when V comes before U (YV12).
fn yuv420_planar_to_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    dst: &mut [u8],
    vu_order: bool,
) -> bool {
    if width == 0 || height == 0 || !width.is_multiple_of(2) {
        return false;
    }
    let stride = stride.max(width);
    // In the single-planar V4L2 layout the chroma planes have half the
    // luma row stride. A non-even stride cannot describe that layout.
    if !stride.is_multiple_of(2) {
        return false;
    }
    let Some(need_dst) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if dst.len() < need_dst {
        return false;
    }
    let cstride = stride / 2;
    let chroma_width = width / 2;
    if cstride < chroma_width {
        return false;
    }
    let chroma_height = height.div_ceil(2);
    let Some(y_plane) = stride.checked_mul(height) else {
        return false;
    };
    let Some(plane_size) = cstride.checked_mul(chroma_height) else {
        return false;
    };
    let Some(v_offset) = y_plane.checked_add(plane_size) else {
        return false;
    };
    let Some(need_src) = cstride
        .checked_mul(chroma_height - 1)
        .and_then(|n| v_offset.checked_add(n))
        .and_then(|n| n.checked_add(chroma_width))
    else {
        return false;
    };
    if src.len() < need_src {
        return false;
    }
    let (u_base, v_base) = if vu_order {
        (v_offset, y_plane)
    } else {
        (y_plane, v_offset)
    };
    for y in 0..height {
        let y_row = y * stride;
        let uv_row = (y / 2) * cstride;
        for x in (0..width).step_by(2) {
            let y0 = i32::from(src[y_row + x]);
            let y1 = i32::from(src[y_row + x + 1]);
            let chroma = uv_row + x / 2;
            let u = i32::from(src[u_base + chroma]) - 128;
            let v = i32::from(src[v_base + chroma]) - 128;
            let out = (y * width + x) * 4;
            write_pixel(dst, out, y0, u, v);
            write_pixel(dst, out + 4, y1, u, v);
        }
    }
    true
}

/// 24-bit RGB (`RGB3`) or BGR (`BGR3`) to BGRA.
fn rgb24_to_bgra(
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    dst: &mut [u8],
    bgr_storage: bool,
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(row_bytes) = width.checked_mul(3) else {
        return false;
    };
    let stride = stride.max(row_bytes);
    let Some(need_src) = stride
        .checked_mul(height - 1)
        .and_then(|n| n.checked_add(row_bytes))
    else {
        return false;
    };
    let Some(need_dst) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if src.len() < need_src || dst.len() < need_dst {
        return false;
    }
    let mut out = 0usize;
    for row in 0..height {
        let start = row * stride;
        let row_src = &src[start..start + row_bytes];
        for pixel in row_src.as_chunks::<3>().0 {
            if bgr_storage {
                dst[out] = pixel[0];
                dst[out + 1] = pixel[1];
                dst[out + 2] = pixel[2];
            } else {
                dst[out] = pixel[2];
                dst[out + 1] = pixel[1];
                dst[out + 2] = pixel[0];
            }
            dst[out + 3] = 255;
            out += 4;
        }
    }
    true
}

fn grey_to_bgra(src: &[u8], width: usize, height: usize, stride: usize, dst: &mut [u8]) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let stride = stride.max(width);
    let Some(need_src) = stride
        .checked_mul(height - 1)
        .and_then(|n| n.checked_add(width))
    else {
        return false;
    };
    let Some(need_dst) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if src.len() < need_src || dst.len() < need_dst {
        return false;
    }
    let mut out = 0usize;
    for row in 0..height {
        let start = row * stride;
        for &value in &src[start..start + width] {
            write_pixel(dst, out, i32::from(value), 0, 0);
            out += 4;
        }
    }
    true
}

/// Convert one raw V4L2 frame into tightly packed BGRA.
fn frame_to_bgra(
    format: PixelFormat,
    src: &[u8],
    width: usize,
    height: usize,
    stride: usize,
    dst: &mut [u8],
) -> bool {
    if width == 0 || height == 0 {
        return false;
    }
    let Some(need_dst) = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
    else {
        return false;
    };
    if dst.len() < need_dst {
        return false;
    }
    match format {
        PixelFormat::Yuyv => yuyv_to_bgra(src, width, height, stride, dst),
        PixelFormat::Uyvy => yuv422_to_bgra(src, width, height, stride, dst, [1, 0, 3, 2]),
        PixelFormat::Yvyu => yuv422_to_bgra(src, width, height, stride, dst, [0, 3, 2, 1]),
        PixelFormat::Vyuy => yuv422_to_bgra(src, width, height, stride, dst, [1, 2, 3, 0]),
        PixelFormat::Nv12 => yuv420_semiplanar_to_bgra(src, width, height, stride, dst, false),
        PixelFormat::Nv21 => yuv420_semiplanar_to_bgra(src, width, height, stride, dst, true),
        PixelFormat::I420 => yuv420_planar_to_bgra(src, width, height, stride, dst, false),
        PixelFormat::Yv12 => yuv420_planar_to_bgra(src, width, height, stride, dst, true),
        PixelFormat::Rgb24 => rgb24_to_bgra(src, width, height, stride, dst, false),
        PixelFormat::Bgr24 => rgb24_to_bgra(src, width, height, stride, dst, true),
        PixelFormat::Grey => grey_to_bgra(src, width, height, stride, dst),
    }
}

/// Some drivers leave `bytesused` at zero for mmap captures; use the whole
/// buffer rather than dropping every frame. A bogus value larger than the
/// buffer is clamped the same way.
fn used_bytes(bytesused: u32, len: usize) -> usize {
    let used = bytesused as usize;
    if used == 0 || used > len { len } else { used }
}

/// The capture thread: poll, convert, try_send. A full encoder channel
/// drops the frame (live content is never worth queueing). A camera gets a
/// startup grace period and a two-second silence timeout so a slow first
/// frame or one missed poll does not end the share immediately.
#[allow(clippy::too_many_arguments)]
fn capture_loop(
    dev: Device,
    width: usize,
    height: usize,
    stride: usize,
    pixel_format: PixelFormat,
    tx: SyncSender<ToEncoder>,
    stop: Arc<AtomicBool>,
    done: tokio::sync::mpsc::UnboundedSender<()>,
) {
    let mut stream = match MmapStream::with_buffers(&dev, Type::VideoCapture, 4) {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!("camera: stream setup failed: {e}");
            let _ = done.send(());
            return;
        }
    };
    stream.set_timeout(Duration::from_millis(500));
    if tx
        .try_send(ToEncoder::Negotiated {
            width: width as u32,
            height: height as u32,
            fps: CAMERA_FPS,
        })
        .is_err()
    {
        let _ = done.send(());
        return;
    }
    let frame_bytes = width * height * 4;
    let mut bgra = vec![0u8; frame_bytes];
    let started = Instant::now();
    let mut last_frame: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match stream.next() {
            Ok((buf, meta)) => {
                last_frame = Some(Instant::now());
                let used = used_bytes(meta.bytesused, buf.len());
                if !frame_to_bgra(pixel_format, &buf[..used], width, height, stride, &mut bgra) {
                    continue;
                }
                let frame = Arc::new(std::mem::take(&mut bgra));
                // Reconnected/full channel: dropping is correct, the
                // next frame is fresher. The encoder's try_send failure
                // also means the share is over; the encoder thread's
                // death reaches the supervisor through `die`.
                let _ = tx.try_send(ToEncoder::Frame {
                    data: frame,
                    stride: width * 4,
                });
                bgra = vec![0u8; frame_bytes];
            }
            Err(e) if e.kind() == ErrorKind::TimedOut || e.kind() == ErrorKind::WouldBlock => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let still_waiting = match last_frame {
                    Some(at) => at.elapsed() < NO_FRAME_TIMEOUT,
                    None => started.elapsed() < STARTUP_GRACE,
                };
                if still_waiting {
                    continue;
                }
                eprintln!("camera: no frame — ending the share");
                break;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("camera: capture failed: {e}");
                break;
            }
        }
    }
    let _ = done.send(());
}

/// The overlay's capture loop: the same V4L2 read as a camera share,
/// but it publishes the newest frame into the screen encoder's slot and
/// never touches the wire. A dead camera clears the slot, so a frozen
/// last picture cannot outlive the device by more than a couple of seconds.
fn overlay_loop(
    dev: Device,
    width: usize,
    height: usize,
    stride: usize,
    pixel_format: PixelFormat,
    stop: Arc<AtomicBool>,
    overlay: CameraOverlay,
) {
    let mut stream = match MmapStream::with_buffers(&dev, Type::VideoCapture, 4) {
        Ok(stream) => stream,
        Err(e) => {
            eprintln!("camera overlay: stream setup failed: {e}");
            overlay.clear();
            return;
        }
    };
    stream.set_timeout(Duration::from_millis(500));
    let frame_bytes = width * height * 4;
    let mut bgra = vec![0u8; frame_bytes];
    let started = Instant::now();
    let mut last_frame: Option<Instant> = None;
    while !stop.load(Ordering::Relaxed) {
        match stream.next() {
            Ok((buf, meta)) => {
                last_frame = Some(Instant::now());
                let used = used_bytes(meta.bytesused, buf.len());
                if !frame_to_bgra(pixel_format, &buf[..used], width, height, stride, &mut bgra) {
                    continue;
                }
                overlay.publish(Arc::new(std::mem::take(&mut bgra)), width, height);
                bgra = vec![0u8; frame_bytes];
            }
            Err(e) if e.kind() == ErrorKind::TimedOut || e.kind() == ErrorKind::WouldBlock => {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                let still_waiting = match last_frame {
                    Some(at) => at.elapsed() < NO_FRAME_TIMEOUT,
                    None => started.elapsed() < STARTUP_GRACE,
                };
                if still_waiting {
                    continue;
                }
                eprintln!("camera overlay: no frame — removing the overlay");
                break;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => {
                eprintln!("camera overlay: capture failed: {e}");
                break;
            }
        }
    }
    overlay.clear();
}

/// Start the overlay's camera capture. The returned handle is joined by
/// the share supervisor; a failure to open a camera is returned to the
/// caller, which logs it and keeps the screen-only share.
pub fn start_overlay(
    stop: Arc<AtomicBool>,
    overlay: CameraOverlay,
) -> Result<std::thread::JoinHandle<()>, String> {
    let OpenedCamera {
        dev,
        format,
        pixel_format,
        card,
    } = open_camera()?;
    let width = format.width as usize;
    let height = format.height as usize;
    let stride = (format.stride as usize).max(pixel_format.row_bytes(width));
    println!(
        "camera overlay: {card} {width}x{height} {} @ {CAMERA_FPS:.0} fps (stride {stride})",
        pixel_format.name()
    );
    std::thread::Builder::new()
        .name("parley-camera-overlay".into())
        .spawn(move || {
            overlay_loop(dev, width, height, stride, pixel_format, stop, overlay);
        })
        .map_err(|e| format!("camera overlay thread: {e}"))
}

/// Start a camera share. Returns the same handles as the screen path:
/// a keyframe poke and a stop controller. Completion is reported as
/// `ShareEvent::Ended` only after both threads have joined.
pub async fn start_camera(
    conn: quinn::Connection,
    video_loss: Arc<AtomicU32>,
    viewer_fps: Arc<AtomicU32>,
    events: tokio::sync::mpsc::UnboundedSender<ShareEvent>,
    options: ShareOptions,
    preview: Option<PreviewSink>,
) -> Result<(ShareHandle, ShareController), String> {
    let OpenedCamera {
        dev,
        format,
        pixel_format,
        card,
    } = open_camera()?;
    let width = format.width as usize;
    let height = format.height as usize;
    let stride = (format.stride as usize).max(pixel_format.row_bytes(width));
    println!(
        "camera: {card} {width}x{height} {} @ {CAMERA_FPS:.0} fps (stride {stride})",
        pixel_format.name()
    );

    let (frame_tx, frame_rx) = std::sync::mpsc::sync_channel::<ToEncoder>(4);
    let pending = Arc::new(AtomicBool::new(false));
    let capture_drops = Arc::new(AtomicU64::new(0));
    let force_idr = Arc::new(AtomicBool::new(false));
    let moq = super::connect_publisher(&options, parley_core::moq_media::ShareKind::Camera, false)
        .await?;
    let handle = ShareHandle {
        flag: force_idr.clone(),
        moq: moq.clone(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let (die_tx, mut die_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<()>();

    let controls = ShareControls::new(&options, None);
    let controls_for_encoder = controls.clone();
    let enc_handle = std::thread::Builder::new()
        .name("parley-camera-encode".into())
        .spawn(move || {
            encoder_thread(
                frame_rx,
                conn,
                force_idr,
                video_loss,
                viewer_fps,
                pending,
                capture_drops,
                die_tx,
                options,
                controls_for_encoder,
                None,
                preview,
                moq,
            )
        })
        .map_err(|e| format!("camera encoder thread: {e}"))?;

    let stop_for_capture = stop.clone();
    let capture_handle = std::thread::Builder::new()
        .name("parley-camera".into())
        .spawn(move || {
            capture_loop(
                dev,
                width,
                height,
                stride,
                pixel_format,
                frame_tx,
                stop_for_capture,
                done_tx,
            )
        })
        .map_err(|e| format!("camera capture thread: {e}"))?;

    let (stop_tx, mut stop_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let stop_for_task = stop.clone();
    let events_for_task = events.clone();
    tokio::spawn(async move {
        tokio::select! {
            _ = stop_rx.recv() => {}
            _ = die_rx.recv() => {}
            _ = done_rx.recv() => {}
        }
        stop_for_task.store(true, Ordering::Relaxed);
        // Join off the runtime: the encoder may be waiting on a frame,
        // and the capture thread may be in its 500 ms poll.
        let _ = tokio::task::spawn_blocking(move || {
            let _ = capture_handle.join();
            let _ = enc_handle.join();
        })
        .await;
        let _ = events_for_task.send(ShareEvent::Ended { external: false });
    });

    Ok((handle, ShareController { stop_tx, controls }))
}

#[cfg(test)]
mod tests {
    use super::{PixelFormat, frame_to_bgra, parse_video_node, used_bytes, yuyv_to_bgra};
    use v4l::FourCC;

    #[test]
    fn yuyv_gray_is_neutral() {
        // Two grey pixels: Y=128 (limited range), U=V=128.
        let src = [128u8, 128, 128, 128];
        let mut dst = [0u8; 8];
        assert!(yuyv_to_bgra(&src, 2, 1, 4, &mut dst));
        assert_eq!(&dst[..4], &[130, 130, 130, 255]);
        assert_eq!(&dst[4..], &[130, 130, 130, 255]);
    }

    #[test]
    fn yuyv_honours_row_stride_and_rejects_short_buffers() {
        // One padded row: 4 bytes of pixels + 4 bytes of padding.
        let src = [128u8, 128, 128, 128, 0, 0, 0, 0];
        let mut dst = [0u8; 8];
        assert!(yuyv_to_bgra(&src, 2, 1, 8, &mut dst));
        assert_eq!(dst[3], 255);
        assert!(!yuyv_to_bgra(&src[..3], 2, 1, 8, &mut dst));
    }

    #[test]
    fn uyvy_keeps_the_same_colour_when_bytes_are_reordered() {
        // UYVY: U=128, Y0=128, V=128, Y1=128.
        let src = [128u8, 128, 128, 128];
        let mut dst = [0u8; 8];
        assert!(frame_to_bgra(PixelFormat::Uyvy, &src, 2, 1, 4, &mut dst));
        assert_eq!(&dst[..4], &[130, 130, 130, 255]);
        assert_eq!(&dst[4..], &[130, 130, 130, 255]);
    }

    #[test]
    fn nv12_and_nv21_convert_with_padded_rows() {
        // 2x2 grey NV12: two rows of Y at stride 4, then one UV row.
        let src = [
            128u8, 128, 0, 0, // Y row 0 (2 bytes + padding)
            128, 128, 0, 0, // Y row 1
            128, 128, 0, 0, // UV row
        ];
        let mut dst = [0u8; 16];
        assert!(frame_to_bgra(PixelFormat::Nv12, &src, 2, 2, 4, &mut dst));
        for pixel in dst.chunks_exact(4) {
            assert_eq!(pixel, &[130, 130, 130, 255]);
        }
        assert!(frame_to_bgra(PixelFormat::Nv21, &src, 2, 2, 4, &mut dst));
        for pixel in dst.chunks_exact(4) {
            assert_eq!(pixel, &[130, 130, 130, 255]);
        }
        assert!(!frame_to_bgra(
            PixelFormat::Nv12,
            &src[..8],
            2,
            2,
            4,
            &mut dst
        ));
    }

    #[test]
    fn planar_yuv_orders_u_and_v() {
        // 2x2 grey I420: 4 Y bytes, 1 U byte, 1 V byte.
        let src = [128u8, 128, 128, 128, 128, 128];
        let mut dst = [0u8; 16];
        assert!(frame_to_bgra(PixelFormat::I420, &src, 2, 2, 2, &mut dst));
        for pixel in dst.chunks_exact(4) {
            assert_eq!(pixel, &[130, 130, 130, 255]);
        }
        assert!(frame_to_bgra(PixelFormat::Yv12, &src, 2, 2, 2, &mut dst));
        assert!(!frame_to_bgra(
            PixelFormat::I420,
            &src[..5],
            2,
            2,
            2,
            &mut dst
        ));
    }

    #[test]
    fn rgb24_and_bgr24_land_in_bgra_order() {
        let rgb = [10u8, 20, 30];
        let mut dst = [0u8; 4];
        assert!(frame_to_bgra(PixelFormat::Rgb24, &rgb, 1, 1, 3, &mut dst));
        assert_eq!(dst, [30, 20, 10, 255]);

        let bgr = [10u8, 20, 30];
        assert!(frame_to_bgra(PixelFormat::Bgr24, &bgr, 1, 1, 3, &mut dst));
        assert_eq!(dst, [10, 20, 30, 255]);
        assert!(!frame_to_bgra(
            PixelFormat::Bgr24,
            &bgr[..2],
            1,
            1,
            3,
            &mut dst
        ));
    }

    #[test]
    fn format_names_and_node_names_parse() {
        assert_eq!(
            PixelFormat::from_fourcc(FourCC::new(b"YUYV")),
            Some(PixelFormat::Yuyv)
        );
        assert_eq!(
            PixelFormat::from_fourcc(FourCC::new(b"NV12")),
            Some(PixelFormat::Nv12)
        );
        assert_eq!(PixelFormat::from_fourcc(FourCC::new(b"MJPG")), None);
        assert_eq!(parse_video_node("video0"), Some(0));
        assert_eq!(parse_video_node("video12"), Some(12));
        assert_eq!(parse_video_node("video"), None);
        assert_eq!(parse_video_node("video1x"), None);
        assert_eq!(parse_video_node("vbi0"), None);
        assert_eq!(used_bytes(0, 100), 100);
        assert_eq!(used_bytes(42, 100), 42);
        assert_eq!(used_bytes(150, 100), 100);
    }
}
