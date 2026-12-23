//! Pictures, sound and video from local files.
//!
//! Pictures are decoded here (pure Rust). Sound and video go through the
//! owner's ffmpeg; nothing is written to disk, ffmpeg hands its output back
//! through a pipe. The functions are general so other senses can reuse them.

use std::{
    ffi::{OsStr, OsString},
    io::Cursor,
    path::{Path, PathBuf},
    process::Stdio,
    time::{Duration, Instant},
};

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits};
use regex::Regex;

use crate::voice::{Segment, Whisper};

const MAX_PICTURE_FILE: u64 = 100 * 1024 * 1024;
/// Longest side sent to the vision model.
const PICTURE_SIDE: u32 = 1600;
const FRAME_SIDE: u32 = 1024;

// ------------------------------------------------------------ file types

pub fn is_picture(start: &[u8]) -> bool {
    image::guess_format(start).is_ok() || heif_brand(start)
}

/// HEIC and AVIF use the MP4 container, so they need telling apart from video.
fn heif_brand(start: &[u8]) -> bool {
    start.get(4..8) == Some(b"ftyp")
        && start.get(8..12).is_some_and(|b| [&b"heic"[..], b"heix", b"hevc", b"mif1", b"msf1", b"avif", b"avis"].contains(&b))
}

pub fn is_media(start: &[u8]) -> bool {
    let at = |offset: usize, mark: &[u8]| start.get(offset..offset + mark.len()) == Some(mark);
    (at(4, b"ftyp") && !heif_brand(start))
        || at(4, b"moov")
        || (at(0, b"RIFF") && (at(8, b"WAVE") || at(8, b"AVI ")))
        || at(0, &[0x1A, 0x45, 0xDF, 0xA3]) // Matroska, WebM
        || at(0, b"ID3")
        || at(0, b"OggS")
        || at(0, b"fLaC")
        || at(0, b"FLV\x01")
        || at(0, &[0x30, 0x26, 0xB2, 0x75]) // WMA, WMV
        || at(0, &[0, 0, 1, 0xBA])
        || at(0, b"#!AMR")
        || (at(0, b"FORM") && at(8, b"AIF"))
        || (at(0, &[0x47]) && at(188, &[0x47]) && at(376, &[0x47])) // MPEG-TS
        || (start.len() > 2 && start[0] == 0xFF && start[1] & 0xE0 == 0xE0 && start[1] < 0xFE) // MP3, AAC
}

// ------------------------------------------------------------ pictures

pub struct Picture {
    pub jpeg: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub format: String,
}

/// Open a picture file and make it ready for the vision model.
pub fn open_picture(path: &Path) -> Result<Picture, String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("could not open the file: {e}"))?;
    if !meta.is_file() {
        return Err("this is not a file".into());
    }
    if meta.len() > MAX_PICTURE_FILE {
        return Err("the picture is too big (the limit is 100 MB)".into());
    }
    let start = crate::documents::head(path)?;
    if heif_brand(&start) {
        return Err("Kuldur cannot open HEIC or AVIF pictures; save it as JPEG or PNG first".into());
    }
    let Ok(format) = image::guess_format(&start) else {
        return Err("this is not a picture Kuldur can open (PNG, JPEG, GIF, WebP, BMP or TIFF)".into());
    };
    let broken = |e: image::ImageError| format!("the picture could not be read: {e}");
    let bytes = std::fs::read(path).map_err(|e| format!("could not open the file: {e}"))?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(30_000);
    limits.max_image_height = Some(30_000);
    limits.max_alloc = Some(400 * 1024 * 1024);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(broken)?;
    let turned = decoder.orientation().map_err(broken)?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > 100_000_000 {
        return Err(format!("the picture is too big ({width} x {height}; the limit is 100 megapixels)"));
    }
    let mut picture = DynamicImage::from_decoder(decoder).map_err(broken)?;
    picture.apply_orientation(turned);
    Ok(Picture {
        width: picture.width(),
        height: picture.height(),
        format: format_name(format),
        jpeg: to_jpeg(picture)?,
    })
}

fn format_name(format: ImageFormat) -> String {
    format!("{format:?}").to_ascii_uppercase()
}

/// Shrink if needed, put on white, and save as JPEG.
pub fn to_jpeg(picture: DynamicImage) -> Result<Vec<u8>, String> {
    let picture = if picture.width().max(picture.height()) > PICTURE_SIDE {
        picture.thumbnail(PICTURE_SIDE, PICTURE_SIDE)
    } else {
        picture
    };
    let mut pixels = picture.to_rgba8();
    for pixel in pixels.pixels_mut() {
        let alpha = u32::from(pixel[3]);
        for channel in 0..3 {
            pixel[channel] = ((u32::from(pixel[channel]) * alpha + 255 * (255 - alpha)) / 255) as u8;
        }
        pixel[3] = 255;
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 88)
        .encode_image(&DynamicImage::ImageRgba8(pixels).to_rgb8())
        .map_err(|e| format!("the picture could not be converted: {e}"))?;
    Ok(out)
}

// ------------------------------------------------------------ ffmpeg

/// Real containers only. Playlists (HLS, concat, DASH) are left out: they can
/// make ffmpeg open other files or addresses named inside them.
const FORMATS: &str = "mov,mp4,matroska,webm,avi,mp3,wav,w64,flac,ogg,aac,asf,mpegts,mpeg,mpegvideo,flv,aiff,amr,caf,mjpeg,h264,hevc,ac3,eac3,opus";

pub struct Ffmpeg {
    exe: PathBuf,
}

#[derive(Debug, Default, Clone, PartialEq)]
pub struct Info {
    pub seconds: Option<f64>,
    pub sound: bool,
    pub video: bool,
}

impl Ffmpeg {
    /// `tools/ffmpeg/` first, then PATH.
    pub fn locate(root: &Path) -> Option<Self> {
        let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let own = root.join("tools").join("ffmpeg");
        let mut places = vec![own.clone(), own.join("bin")];
        if let Some(path) = std::env::var_os("PATH") {
            // A relative entry could point into the workspace.
            places.extend(std::env::split_paths(&path).filter(|p| p.is_absolute()));
        }
        places.into_iter().map(|p| p.join(name)).find(|p| p.is_file()).map(|exe| Self { exe })
    }

    /// Run ffmpeg on one input. Returns its output and its messages.
    async fn run(&self, file: &Path, range: Option<(f64, f64)>, args: &[&str], limit: Duration) -> Result<(Vec<u8>, String, bool), String> {
        let mut input = OsString::from("file:");
        input.push(file);
        let mut command = tokio::process::Command::new(&self.exe);
        command.args(["-hide_banner", "-nostdin", "-threads", "2", "-protocol_whitelist", "file,pipe", "-format_whitelist", FORMATS]);
        if let Some((start, length)) = range {
            command.args(["-ss", &format!("{start:.3}"), "-t", &format!("{length:.3}")]);
        }
        command.args([OsStr::new("-i"), &input]).args(args);
        command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // no console window
        let output = tokio::time::timeout(limit, command.output())
            .await
            .map_err(|_| "ffmpeg took too long, so it was stopped".to_string())?
            .map_err(|e| format!("could not start ffmpeg: {e}"))?;
        Ok((output.stdout, String::from_utf8_lossy(&output.stderr).into_owned(), output.status.success()))
    }

    pub async fn probe(&self, file: &Path) -> Result<Info, String> {
        // Without an output ffmpeg describes the input and stops with an error.
        let (_, about, _) = self.run(file, None, &[], Duration::from_secs(30)).await?;
        let info = parse_info(&about);
        if !info.sound && !info.video {
            return Err(format!("ffmpeg found no sound or video in this file{}", reason(&about)));
        }
        Ok(info)
    }

    /// 16 kHz mono sound of a range, as signed 16-bit samples.
    pub async fn sound(&self, file: &Path, start: f64, length: f64) -> Result<Vec<u8>, String> {
        let args = ["-map", "0:a:0", "-vn", "-ac", "1", "-ar", "16000", "-f", "s16le", "pipe:1"];
        let (samples, log, ok) = self.run(file, Some((start, length)), &args, Duration::from_secs(180)).await?;
        if !ok {
            return Err(format!("ffmpeg could not read the sound{}", reason(&log)));
        }
        Ok(samples)
    }

    /// Seconds after `start` where the picture changes to another scene.
    pub async fn scenes(&self, file: &Path, start: f64, length: f64) -> Result<Vec<f64>, String> {
        let args = ["-map", "0:V:0", "-an", "-vf", "scale=320:-2,select='gt(scene,0.3)',showinfo", "-f", "null", "-"];
        let (_, log, _) = self.run(file, Some((start, length)), &args, Duration::from_secs(90)).await?;
        Ok(parse_scenes(&log))
    }

    /// One frame as a JPEG.
    pub async fn frame(&self, file: &Path, at: f64) -> Result<Vec<u8>, String> {
        let scale = format!("scale='min({FRAME_SIDE},iw)':-2");
        let args = ["-map", "0:V:0", "-an", "-frames:v", "1", "-vf", &scale, "-q:v", "4", "-c:v", "mjpeg", "-f", "image2pipe", "pipe:1"];
        let (jpeg, log, _) = self.run(file, Some((at, 5.0)), &args, Duration::from_secs(60)).await?;
        if jpeg.is_empty() {
            return Err(format!("ffmpeg could not take a frame{}", reason(&log)));
        }
        Ok(jpeg)
    }
}

/// The last thing ffmpeg said, which is usually the cause.
fn reason(log: &str) -> String {
    log.lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("At least one output"))
        .map(|l| format!(": {}", l.chars().take(200).collect::<String>()))
        .unwrap_or_default()
}

fn parse_info(about: &str) -> Info {
    let duration = Regex::new(r"(?m)^\s+Duration: (\d+):(\d+):(\d+(?:\.\d+)?)").unwrap();
    let streams = Regex::new(r"(?m)^\s+Stream #0:\d+.*?: (Video|Audio): .*$").unwrap();
    let mut info = Info {
        seconds: duration.captures(about).map(|c| {
            let number = |i: usize| c[i].parse::<f64>().unwrap_or(0.0);
            number(1) * 3600.0 + number(2) * 60.0 + number(3)
        }),
        ..Info::default()
    };
    for stream in streams.captures_iter(about) {
        match &stream[1] {
            "Audio" => info.sound = true,
            // An album cover is a picture, not a video.
            _ => info.video |= !stream[0].contains("(attached pic)"),
        }
    }
    info
}

fn parse_scenes(log: &str) -> Vec<f64> {
    Regex::new(r"showinfo.*? pts_time:\s*(\d+(?:\.\d+)?)")
        .unwrap()
        .captures_iter(log)
        .filter_map(|c| c[1].parse().ok())
        .collect()
}

/// Wrap 16 kHz mono samples as a WAV file.
pub fn wav(samples: &[u8]) -> Vec<u8> {
    let size = samples.len() as u32;
    let mut out = Vec::with_capacity(samples.len() + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(size + 36).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&16_000u32.to_le_bytes());
    out.extend_from_slice(&32_000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&size.to_le_bytes());
    out.extend_from_slice(samples);
    out
}

fn loudest(samples: &[u8]) -> u16 {
    samples.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b).unsigned_abs()).max().unwrap_or(0)
}

/// Split the range into equal slots and take one moment from each: a scene
/// change if the slot has one, else its middle.
pub fn pick_moments(length: f64, count: usize, scenes: &[f64]) -> Vec<f64> {
    let slot = length / count.max(1) as f64;
    (0..count.max(1))
        .map(|i| {
            let (from, to) = (slot * i as f64, slot * (i + 1) as f64);
            scenes
                .iter()
                .find(|s| **s >= from && **s < to)
                // A little later, when a fade has settled.
                .map(|s| (s + 0.3).min((s + to) / 2.0))
                .unwrap_or((from + to) / 2.0)
        })
        .collect()
}

// ------------------------------------------------------------ watching

const DEFAULT_LENGTH: f64 = 120.0;
const MAX_LENGTH: f64 = 300.0;
const MAX_FRAMES: usize = 8;
const LOOK_BUDGET: Duration = Duration::from_secs(240);

pub fn clock(seconds: f64) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{:02}:{:02}", s / 60, s % 60)
    }
}

/// Listen to and look at part of a local file and write down one timeline.
pub async fn watch(file: &Path, start: f64, length: Option<f64>, question: &str, root: &Path) -> Result<String, String> {
    let ffmpeg = Ffmpeg::locate(root).ok_or(
        "ffmpeg is not installed, and Kuldur needs it to open sound and video. The owner can install it (for example `winget install Gyan.FFmpeg` or `brew install ffmpeg`) or put the ffmpeg program in tools/ffmpeg/",
    )?;
    let info = ffmpeg.probe(file).await?;
    let start = if start.is_finite() { start.max(0.0) } else { 0.0 };
    let mut length = length.filter(|l| l.is_finite() && *l > 0.0).unwrap_or(DEFAULT_LENGTH).clamp(1.0, MAX_LENGTH);
    if let Some(total) = info.seconds {
        if start >= total {
            return Err(format!("start is after the end; the file is {} long ({total:.0} seconds)", clock(total)));
        }
        length = length.min(total - start);
    }

    let mut events: Vec<(f64, String)> = Vec::new();
    let mut notes = Vec::new();
    let mut worked = false;

    if info.sound {
        match listen(&ffmpeg, file, start, length, root).await {
            Ok(Heard::Silence) => {
                worked = true;
                notes.push("Sound: silence in this part.".to_string());
            }
            Ok(Heard::Speech(lines)) => {
                worked = true;
                if lines.is_empty() {
                    notes.push("Sound: something plays, but there is no speech to write down (music or noise).".into());
                }
                events.extend(lines.into_iter().map(|l| (start + l.start, format!("heard: {}", l.text))));
            }
            Err(error) => notes.push(format!("Kuldur could not hear it: {error}")),
        }
    } else {
        notes.push("The file has no sound.".into());
    }

    if info.video {
        match see(&ffmpeg, file, start, length, question).await {
            Ok((frames, note)) => {
                worked = true;
                events.extend(frames);
                notes.extend(note);
            }
            Err(error) => notes.push(format!("Kuldur could not see it: {error}")),
        }
    } else {
        notes.push("The file has no video.".into());
    }
    if !worked {
        return Err(notes.join(" "));
    }

    events.sort_by(|a, b| a.0.total_cmp(&b.0));
    let kind = if info.video { "video" } else { "sound" };
    let total = info.seconds.map(clock).unwrap_or_else(|| "unknown length".into());
    let mut end = start + length;
    let mut lines = String::new();
    let mut used = 0;
    for (at, text) in &events {
        let line = format!("[{}] {text}\n", clock(*at));
        used += line.chars().count();
        if used > crate::documents::PART && !lines.is_empty() {
            // Continue from here next time instead of losing the rest.
            end = at.max(start + 1.0);
            break;
        }
        lines.push_str(&line);
    }
    let mut out = format!("{kind}, {total} long. This part: {} to {}.\n{}\n{lines}", clock(start), clock(end), notes.join("\n"));
    if info.seconds.is_none_or(|total| end < total - 0.5) {
        out.push_str(&format!("[More: call watch_media again with start={}]\n", end.floor()));
    }
    Ok(out)
}

enum Heard {
    Silence,
    Speech(Vec<Segment>),
}

async fn listen(ffmpeg: &Ffmpeg, file: &Path, start: f64, length: f64, root: &Path) -> Result<Heard, String> {
    let whisper = Whisper::locate(root).ok_or("the speech program (whisper) or its model is not installed; see Settings > Setup")?;
    let samples = ffmpeg.sound(file, start, length).await?;
    // Whisper invents words when it is given silence.
    if loudest(&samples) < 100 {
        return Ok(Heard::Silence);
    }
    let lines = whisper
        .transcribe_timed(&wav(&samples), &root.join("data").join("tmp"))
        .await
        .map_err(|e| e.to_string())?;
    Ok(Heard::Speech(lines))
}

type Seen = (Vec<(f64, String)>, Option<String>);

async fn see(ffmpeg: &Ffmpeg, file: &Path, start: f64, length: f64, question: &str) -> Result<Seen, String> {
    use base64::Engine;

    crate::senses::vision_model().await?;
    let count = ((length / 10.0).ceil() as usize).clamp(1, MAX_FRAMES);
    // Finding scenes is a bonus; without them the frames are spread evenly.
    let scenes = ffmpeg.scenes(file, start, length).await.unwrap_or_default();
    let mut prompt = "This is one frame of a video. Say in one or two short sentences what it shows, and copy any text on it.".to_string();
    if !question.trim().is_empty() {
        prompt.push_str(&format!(" The viewer wants to know: {}", question.trim()));
    }
    let began = Instant::now();
    let mut seen = Vec::new();
    let mut note = None;
    for moment in pick_moments(length, count, &scenes) {
        if began.elapsed() > LOOK_BUDGET {
            note = Some(format!("Looking was slow, so only {} of {count} frames were described.", seen.len()));
            break;
        }
        let at = start + moment;
        let result = match ffmpeg.frame(file, at).await {
            Ok(jpeg) => crate::senses::look_for(&[base64::engine::general_purpose::STANDARD.encode(jpeg)], &prompt, 200).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(text) => seen.push((at, format!("seen: {}", text.split_whitespace().collect::<Vec<_>>().join(" ")))),
            Err(error) => note = Some(format!("A frame could not be described: {error}")),
        }
    }
    if seen.is_empty() {
        return Err(note.unwrap_or_else(|| "no frame could be described".into()));
    }
    Ok((seen, note))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage};

    #[test]
    fn pictures_in_every_format() {
        let dir = tempfile::tempdir().unwrap();
        let source = DynamicImage::ImageRgba8(RgbaImage::from_pixel(2000, 500, Rgba([200, 0, 0, 255])));
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Gif, ImageFormat::WebP, ImageFormat::Bmp, ImageFormat::Tiff] {
            // The name says nothing; the content decides.
            let path = dir.path().join("picture.dat");
            let source = if format == ImageFormat::Jpeg { source.to_rgb8().into() } else { source.clone() };
            source.save_with_format(&path, format).unwrap();
            let picture = open_picture(&path).unwrap_or_else(|e| panic!("{format:?}: {e}"));
            assert_eq!((picture.width, picture.height), (2000, 500));
            let sent = image::load_from_memory(&picture.jpeg).unwrap().to_rgb8();
            assert_eq!(sent.dimensions(), (1600, 400));
            assert!(sent.get_pixel(10, 10)[0] > 180 && sent.get_pixel(10, 10)[1] < 25, "{format:?}");
        }
        // See-through parts become white, not black.
        let path = dir.path().join("clear.png");
        RgbaImage::from_pixel(4, 4, Rgba([0, 0, 0, 0])).save(&path).unwrap();
        let sent = image::load_from_memory(&open_picture(&path).unwrap().jpeg).unwrap().to_rgb8();
        assert!(sent.get_pixel(1, 1)[0] > 250);
    }

    #[test]
    fn bad_pictures_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let try_ = |bytes: &[u8]| {
            let path = dir.path().join("x");
            std::fs::write(&path, bytes).unwrap();
            open_picture(&path).err().unwrap()
        };
        assert!(try_(b"hello").contains("not a picture"));
        assert!(try_(b"\x89PNG\r\n\x1a\nbroken").contains("could not be read"));
        assert!(try_(b"\0\0\0\x18ftypheic\0\0\0\0").contains("HEIC"));
        // A tiny BMP that claims to be 25,000 x 25,000.
        let mut huge = b"BM\x46\0\0\0\0\0\0\0\x36\0\0\0\x28\0\0\0".to_vec();
        huge.extend(25_000u32.to_le_bytes());
        huge.extend(25_000u32.to_le_bytes());
        huge.extend(b"\x01\0\x18\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0");
        huge.extend([0; 16]);
        assert!(try_(&huge).contains("too big"));
    }

    #[test]
    fn tells_media_from_pictures_and_text() {
        assert!(is_media(b"\0\0\0\x18ftypisom") && !is_media(b"\0\0\0\x18ftypavif"));
        assert!(is_media(b"RIFF\0\0\0\0WAVE") && !is_media(b"RIFF\0\0\0\0WEBP"));
        assert!(is_media(&[0xFF, 0xFB, 0x90]) && !is_media(&[0xFF, 0xFE, b'a']) && !is_media(b"plain text"));
    }

    #[test]
    fn reads_what_ffmpeg_says() {
        let about = "Input #0, mov\n  Metadata:\n    title : x\n  Duration: 01:02:03.50, start: 0.0\n  Stream #0:0[0x1](und): Video: h264, 640x360\n  Stream #0:1(eng): Audio: aac, 44100 Hz\n";
        assert_eq!(parse_info(about), Info { seconds: Some(3723.5), sound: true, video: true });
        let song = "  Duration: 00:00:10.00\n  Stream #0:0: Audio: mp3\n  Stream #0:1: Video: mjpeg, 300x300 (attached pic)\n";
        assert_eq!(parse_info(song), Info { seconds: Some(10.0), sound: true, video: false });
        assert_eq!(parse_info("  Duration: N/A\n"), Info::default());
        assert_eq!(parse_scenes("[Parsed_showinfo_2 @ 0] n:   0 pts:  4 pts_time:4       dur\nx\n[Parsed_showinfo_2 @ 0] n: 1 pts: 9 pts_time:9.25 dur"), [4.0, 9.25]);
        assert_eq!(reason("one\nInvalid data found\n\n"), ": Invalid data found");
    }

    #[test]
    fn frames_cover_the_range_and_prefer_scenes() {
        assert_eq!(pick_moments(40.0, 4, &[]), [5.0, 15.0, 25.0, 35.0]);
        assert_eq!(pick_moments(40.0, 4, &[12.0, 14.0, 39.9]), [5.0, 12.3, 25.0, 39.95]);
        assert_eq!((clock(65.9), clock(3725.0)), ("01:05".into(), "1:02:05".into()));
    }

    /// Run ffmpeg to make a clip. None when this machine has no ffmpeg.
    fn clip(dir: &Path, name: &str, args: &[&str]) -> Option<(Ffmpeg, PathBuf)> {
        let Some(ffmpeg) = Ffmpeg::locate(dir) else {
            eprintln!("skipped: ffmpeg is not installed");
            return None;
        };
        let path = dir.join(name);
        let made = std::process::Command::new(&ffmpeg.exe).args(["-v", "error", "-y"]).args(args).arg(&path).output().unwrap();
        assert!(made.status.success(), "{}", String::from_utf8_lossy(&made.stderr));
        Some((ffmpeg, path))
    }

    #[tokio::test]
    async fn sound_scenes_and_frames_from_a_real_clip() {
        let dir = tempfile::tempdir().unwrap();
        // 3 s red, then 3 s blue, with a tone.
        let Some((ffmpeg, path)) = clip(dir.path(), "with space 100%d.mp4", &[
            "-f", "lavfi", "-i", "color=red:s=320x240:d=3:r=10", "-f", "lavfi", "-i", "color=blue:s=320x240:d=3:r=10",
            "-f", "lavfi", "-i", "sine=frequency=440:duration=6", "-filter_complex", "[0][1]concat=n=2[v]", "-map", "[v]", "-map", "2:a", "-pix_fmt", "yuv420p",
        ]) else { return };
        assert_eq!(crate::documents::detect(&path).unwrap(), crate::documents::Kind::Media);
        let info = ffmpeg.probe(&path).await.unwrap();
        assert!(info.sound && info.video && (info.seconds.unwrap() - 6.0).abs() < 0.2);
        let samples = ffmpeg.sound(&path, 1.0, 2.0).await.unwrap();
        assert!((samples.len() as f64 / 32_000.0 - 2.0).abs() < 0.05);
        assert!(loudest(&samples) > 1000);
        let scenes = ffmpeg.scenes(&path, 1.0, 5.0).await.unwrap();
        assert!(scenes.len() == 1 && (scenes[0] - 2.0).abs() < 0.15, "{scenes:?}");
        for (at, channel) in [(1.0, 0), (4.5, 2)] {
            let frame = image::load_from_memory(&ffmpeg.frame(&path, at).await.unwrap()).unwrap().to_rgb8();
            assert_eq!(frame.dimensions(), (320, 240));
            assert!(frame.get_pixel(100, 100)[channel] > 200);
        }
        assert!(watch(&path, 60.0, None, "", dir.path()).await.unwrap_err().contains("after the end"));
        // No speech program in this root, and maybe no vision model: say so.
        if crate::senses::vision_model().await.is_err() {
            let error = watch(&path, 0.0, None, "", dir.path()).await.unwrap_err();
            assert!(error.contains("whisper") && error.contains("could not see"), "{error}");
        }
    }

    #[tokio::test]
    async fn playlists_and_junk_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let Some((ffmpeg, secret)) = clip(dir.path(), "secret.wav", &["-f", "lavfi", "-i", "sine=duration=1"]) else { return };
        for (name, text) in [
            ("list.mp4", format!("#EXTM3U\n#EXTINF:1,\n{}\n#EXT-X-ENDLIST\n", secret.display())),
            ("concat.mp4", format!("ffconcat version 1.0\nfile '{}'\n", secret.display())),
            ("junk.mp4", "\0\0\0\x18ftypisom junk".into()),
        ] {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            assert!(ffmpeg.probe(&path).await.is_err(), "{name}");
        }
    }
}
