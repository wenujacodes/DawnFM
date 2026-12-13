//! Apple's motion sleeves, played locally.
//!
//! The clip is HLS, but each variant's media playlist is a single byte-ranged
//! fragmented MP4, so it downloads as one file and Media Foundation decodes it
//! off the UI thread. Only the newest frame is kept: the UI turns it into a
//! texture and draws it in place of the still sleeve.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, Weak};
use std::time::{Duration, Instant};

pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub struct Motion {
    #[allow(dead_code)] // read once `DECODES` is on
    url: String,
    latest: Mutex<Option<Arc<Frame>>>,
    version: AtomicU64,
    stop: Arc<AtomicBool>,
}

impl Motion {
    fn new(url: &str) -> Self {
        Self { url: url.to_owned(), latest: Mutex::new(None), version: AtomicU64::new(0), stop: Arc::new(AtomicBool::new(false)) }
    }

    /// The newest frame, with the counter that says it changed.
    pub fn latest(&self) -> Option<(u64, Arc<Frame>)> {
        let frame = self.latest.lock().ok()?.clone()?;
        Some((self.version.load(Ordering::Acquire), frame))
    }

    #[allow(dead_code)] // for when `DECODES` is on
    pub fn url(&self) -> &str {
        &self.url
    }

    /// Stop decoding: the page that showed this clip is gone.
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    #[allow(dead_code)] // the decoder calls this once `DECODES` is on
    fn publish(&self, ctx: &egui::Context, w: usize, h: usize, rgba: Vec<u8>) {
        if let Ok(mut slot) = self.latest.lock() {
            *slot = Some(Arc::new(Frame { w, h, rgba }));
        }
        self.version.fetch_add(1, Ordering::Release);
        ctx.request_repaint();
    }
}

impl Drop for Motion {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Media Foundation plays the clip on Windows; AVFoundation plays it on macOS.
const DECODES: bool = cfg!(any(target_os = "macos", windows));

static STREAMS: LazyLock<Mutex<HashMap<String, Weak<Motion>>>> = LazyLock::new(Default::default);

/// Start (or reuse) the clip at `master`, decoded no wider than `max_width`.
pub fn play(ctx: &egui::Context, master: &str, max_width: u32) -> Arc<Motion> {
    if !DECODES {
        return Arc::new(Motion::new(master));
    }
    let key = format!("{max_width}:{master}");
    if let Ok(mut streams) = STREAMS.lock() {
        if let Some(m) = streams.get(&key).and_then(Weak::upgrade) {
            return m;
        }
        let motion = Arc::new(Motion::new(master));
        streams.insert(key, Arc::downgrade(&motion));
        let (this, ctx, url) = (motion.clone(), ctx.clone(), master.to_owned());
        let _ = std::thread::Builder::new().name("motion".into()).spawn(move || run(this, ctx, url, max_width));
        return motion;
    }
    Arc::new(Motion::new(master))
}

fn run(motion: Arc<Motion>, ctx: egui::Context, master: String, max_width: u32) {
    let Some(path) = fetch(&master, max_width) else {
        log::info!("apple: no motion clip downloaded");
        return;
    };
    decode(&motion, &path, &ctx, max_width);
}

/// Pick a variant and save the clip to the cache; a saved copy is reused.
fn fetch(master: &str, max_width: u32) -> Option<PathBuf> {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().ok()?;
    rt.block_on(async {
        use sha1::{Digest, Sha1};
        let http = crate::proxy::http();
        let media = crate::apple::variant(&http, master, max_width).await?;
        let file = crate::apple::media_file(&http, &media).await?;
        let dir = crate::data_dir().join("motion");
        std::fs::create_dir_all(&dir).ok()?;
        let name = format!("{:x}", Sha1::digest(file.as_bytes()));
        let path = dir.join(format!("{}.mp4", &name[..32]));
        if std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0) > 1024 {
            return Some(path);
        }
        let bytes = http
            .get(&file)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .bytes()
            .await
            .ok()?;
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, &bytes).ok()?;
        std::fs::rename(&tmp, &path).ok()?;
        log::info!("apple: motion clip {:.0} KB cached", bytes.len() as f64 / 1024.0);
        Some(path)
    })
}

#[cfg(windows)]
fn decode(motion: &Arc<Motion>, path: &std::path::Path, ctx: &egui::Context, max_width: u32) {
    use windows::Win32::Media::MediaFoundation::{MFShutdown, MFStartup, MFSTARTUP_FULL, MF_VERSION};
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            return;
        }
        if MFStartup(MF_VERSION, MFSTARTUP_FULL).is_err() {
            CoUninitialize();
            return;
        }
        let mut wide: Vec<u16> = path.to_string_lossy().encode_utf16().collect();
        wide.push(0);
        let url = windows::core::PCWSTR(wide.as_ptr());
        // Each pass plays the clip once; then it starts again from the top.
        for _ in 0..100 {
            if motion.stop.load(Ordering::Relaxed) || !play_once(motion, ctx, url, max_width) {
                break;
            }
        }
        let _ = MFShutdown();
        CoUninitialize();
    }
}

#[cfg(windows)]
unsafe fn play_once(motion: &Motion, ctx: &egui::Context, url: windows::core::PCWSTR, max_width: u32) -> bool {
    use windows::Win32::Media::MediaFoundation::*;
    let played = unsafe {
        (|| -> windows::core::Result<bool> {
            let mut attrs = None;
            MFCreateAttributes(&mut attrs, 1)?;
            let attrs = attrs.unwrap();
            // Lets the reader hand back RGB32 rather than the decoder's NV12.
            attrs.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
            let reader = MFCreateSourceReaderFromURL(url, &attrs)?;
            let stream = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(stream, true)?;
            let ty = MFCreateMediaType()?;
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
            // Decode straight to the size on screen: a native 1080p frame is ~4.6 MB of
            // RGBA and the texture holds another copy. The video processor does the scale.
            if max_width >= 2
                && let Ok(native) = reader.GetNativeMediaType(stream, 0)
                && let Ok(size) = native.GetUINT64(&MF_MT_FRAME_SIZE)
            {
                let (nw, nh) = ((size >> 32) as u32, (size & 0xffff_ffff) as u32);
                if nw > 0 && nh > 0 && max_width < nw {
                    let w = max_width & !1;
                    let h = (((nh as u64 * w as u64) / nw as u64) as u32 & !1).max(2);
                    let _ = ty.SetUINT64(&MF_MT_FRAME_SIZE, ((w as u64) << 32) | h as u64);
                }
            }
            if reader.SetCurrentMediaType(stream, None, &ty).is_err() {
                // A clip that refuses the scaled type still plays at its native size.
                let ty = MFCreateMediaType()?;
                ty.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                ty.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
                reader.SetCurrentMediaType(stream, None, &ty)?;
            }
            let current = reader.GetCurrentMediaType(stream)?;
            let size = current.GetUINT64(&MF_MT_FRAME_SIZE)?;
            let (w, h) = ((size >> 32) as usize, (size & 0xffff_ffff) as usize);
            if w == 0 || h == 0 {
                return Ok(false);
            }
            let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map(|s| s as i32).unwrap_or(-(w as i32 * 4));
            let row = w * 4;
            let start = Instant::now();
            let mut base: Option<i64> = None;
            let mut last: Option<Instant> = None;
            loop {
                if motion.stop.load(Ordering::Relaxed) {
                    return Ok(false);
                }
                let (mut flags, mut ts) = (0u32, 0i64);
                let mut sample: Option<IMFSample> = None;
                reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ts), Some(&mut sample))?;
                if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                    return Ok(false);
                }
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(true);
                }
                let Some(sample) = sample else { continue };
                let base = *base.get_or_insert(ts);
                // Timestamps are in 100 ns units.
                let due = Duration::from_micros(((ts - base).max(0) / 10) as u64);
                let elapsed = start.elapsed();
                if due > elapsed {
                    std::thread::sleep(due - elapsed);
                }
                // 30 fps is plenty for a sleeve; faster clips would only churn uploads.
                if last.is_some_and(|t| t.elapsed() < Duration::from_millis(33)) {
                    continue;
                }
                last = Some(Instant::now());
                let buffer = sample.ConvertToContiguousBuffer()?;
                let (mut src, mut len) = (std::ptr::null_mut(), 0u32);
                buffer.Lock(&mut src, None, Some(&mut len))?;
                let mut rgba = vec![0u8; row * h];
                if !src.is_null() && len as usize >= row * h {
                    let data = std::slice::from_raw_parts(src, len as usize);
                    let (stride, bottom_up) = layout(w, h, data.len(), stride);
                    for y in 0..h {
                        let o = if bottom_up { h - 1 - y } else { y } * stride;
                        if o + row > data.len() {
                            break;
                        }
                        for x in 0..w {
                            let i = o + x * 4;
                            let j = (y * w + x) * 4;
                            rgba[j] = data[i + 2];
                            rgba[j + 1] = data[i + 1];
                            rgba[j + 2] = data[i];
                            rgba[j + 3] = 255;
                        }
                    }
                }
                buffer.Unlock()?;
                if motion.version.load(Ordering::Acquire) == 0 {
                    log::info!("apple: motion playing at {w}x{h}");
                }
                motion.publish(ctx, w, h, rgba);
            }
        })()
    };
    match played {
        Ok(ok) => ok,
        Err(e) => {
            log::warn!("apple: motion decode failed: {e}");
            false
        }
    }
}

/// Decodes an Apple motion-sleeve clip with AVFoundation (macOS).
///
/// The clip is a fragmented MP4 downloaded to the cache. We read it frame by
/// frame with an `AVAssetReader`, request 32BGRA frames, convert them to RGBA
/// and publish the newest frame for the UI to paint in place of the still sleeve.
#[cfg(target_os = "macos")]
#[allow(deprecated)] // tracksWithMediaType is deprecated but avoids loading blocks on a local cache file.
fn decode(motion: &Arc<Motion>, path: &std::path::Path, ctx: &egui::Context, _max_width: u32) {
    use core::ffi::c_void;
    use objc2::rc::Retained;
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_av_foundation::{
        AVAsset, AVAssetReader, AVAssetReaderTrackOutput, AVAssetTrack, AVMediaTypeVideo,
    };
    use objc2_foundation::{
        ns_string, NSArray, NSDictionary, NSUInteger, NSString, NSURL,
    };

    // CoreVideo C accessors for reading the decoded pixel buffer.
    unsafe extern "C" {
        fn CVPixelBufferLockBaseAddress(pixelBuffer: *mut c_void, flags: u32) -> i32;
        fn CVPixelBufferUnlockBaseAddress(pixelBuffer: *mut c_void, flags: u32);
        fn CVPixelBufferGetBaseAddress(pixelBuffer: *const c_void) -> *mut c_void;
        fn CVPixelBufferGetWidth(pixelBuffer: *const c_void) -> usize;
        fn CVPixelBufferGetHeight(pixelBuffer: *const c_void) -> usize;
        fn CVPixelBufferGetBytesPerRow(pixelBuffer: *const c_void) -> usize;
        fn CVPixelBufferGetPixelFormatType(pixelBuffer: *const c_void) -> u32;
    }

    // kCVPixelFormatType_32BGRA = 0x42475241 ('BGRA' bytes in memory).
    const BGRA: u32 = 0x42475241;

    unsafe {
        let ns_path = NSString::from_str(&path.to_string_lossy());
        let url: Retained<NSURL> = msg_send![class!(NSURL), fileURLWithPath: &*ns_path];
        let asset = AVAsset::assetWithURL(&*url);

        // The video track isn't available until the asset has loaded it; poll for it
        // (a local cache file loads quickly) instead of using loading blocks.
        let media_type = AVMediaTypeVideo.expect("apple: AVMediaTypeVideo missing");
        let mut track: Option<Retained<AVAssetTrack>> = None;
        for _ in 0..200 {
            if motion.stop.load(Ordering::Relaxed) {
                return;
            }
            let tracks: Retained<NSArray<AVAssetTrack>> = asset.tracksWithMediaType(media_type);
            if let Some(t) = tracks.firstObject() {
                track = Some(t);
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let track = match track {
            Some(t) => t,
            None => {
                log::warn!("apple: no video track in motion clip");
                return;
            }
        };

        // Replay the clip until the page goes away, like the Windows decoder does.
        for _ in 0..100 {
            if motion.stop.load(Ordering::Relaxed) {
                break;
            }
            let reader = match AVAssetReader::assetReaderWithAsset_error(&*asset) {
                Ok(r) => r,
                Err(_) => {
                    log::warn!("apple: failed to create asset reader");
                    break;
                }
            };

            let num: Retained<AnyObject> =
                msg_send![class!(NSNumber), numberWithUnsignedInt: BGRA as NSUInteger];
            let key = ns_string!("kCVPixelBufferPixelFormatTypeKey");
            let dict: Retained<NSDictionary<NSString, AnyObject>> =
                NSDictionary::from_slices(&[&*key], &[&*num]);
            let settings: &NSDictionary<NSString, AnyObject> = &*dict;

            let output: Retained<AVAssetReaderTrackOutput> =
                AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                    &*track,
                    Some(settings),
                );
            reader.addOutput(&*output);
            if !reader.startReading() {
                log::warn!("apple: failed to start reading motion clip");
                break;
            }

            let mut last = Instant::now();
            loop {
                if motion.stop.load(Ordering::Relaxed) {
                    break;
                }
                let sample = match output.copyNextSampleBuffer() {
                    Some(s) => s,
                    None => break, // end of stream: replay the clip in the outer loop
                };
                let Some(pixel_buf) = sample.image_buffer() else {
                    continue;
                };
                let pb_ptr: *mut c_void = &*pixel_buf as *const _ as *mut c_void;

                CVPixelBufferLockBaseAddress(pb_ptr, 0);
                let base = CVPixelBufferGetBaseAddress(pb_ptr) as *mut u8;
                let width = CVPixelBufferGetWidth(pb_ptr);
                let height = CVPixelBufferGetHeight(pb_ptr);
                let bytes_per_row = CVPixelBufferGetBytesPerRow(pb_ptr);
                let format = CVPixelBufferGetPixelFormatType(pb_ptr);
                let ok = width > 0 && height > 0 && format == BGRA;
                CVPixelBufferUnlockBaseAddress(pb_ptr, 0);
                if !ok {
                    continue;
                }

                // Throttle to ~30 fps so we don't churn texture uploads for a sleeve.
                if last.elapsed() < Duration::from_millis(33) {
                    continue;
                }
                last = Instant::now();

                let mut rgba = vec![0u8; width * height * 4];
                for y in 0..height {
                    let row = base.add(y * bytes_per_row);
                    for x in 0..width {
                        let px = row.add(x * 4);
                        let (r, g, b, a) = (*px.add(2), *px.add(1), *px.add(0), *px.add(3));
                        let o = x * 4;
                        rgba[o] = r;
                        rgba[o + 1] = g;
                        rgba[o + 2] = b;
                        rgba[o + 3] = a;
                    }
                }
                motion.publish(ctx, width, height, rgba);
            }
        }
    }
}

/// Platforms without a decoder: motion sleeves stay still.
#[cfg(not(any(target_os = "macos", windows)))]
fn decode(_motion: &Arc<Motion>, _path: &std::path::Path, _ctx: &egui::Context, _max_width: u32) {}

/// The frame buffer's real row length in bytes, and whether its rows run bottom-up. Media
/// Foundation's video processor pads the frame (a 1080 px clip comes back 1088 px wide, rows
/// 4352 bytes apart) but still reports the unpadded stride, which would shear every row by
/// 8 px; the buffer's length gives the padded one away.
#[cfg(windows)]
fn layout(w: usize, h: usize, len: usize, reported: i32) -> (usize, bool) {
    let row = w * 4;
    let bottom_up = reported < 0;
    let reported = if reported == 0 { row as i32 } else { reported }.unsigned_abs() as usize;
    let fits = |s: usize| s >= row && len % s == 0 && (h..h + 64).contains(&(len / s));
    if fits(reported) {
        return (reported, bottom_up);
    }
    for rows in h..h + 64 {
        let s = len / rows;
        if len % rows == 0 && s >= row && s <= row + 256 {
            return (s, bottom_up);
        }
    }
    (reported.max(row), bottom_up)
}
