//! Video and synchronization extras: the movie's own audio (heard only while the Movie window or
//! the inspector's Movie area is open, at the Movie project settings' Volume and on their Output
//! device), the inspector's Movie area, Pickup Clock on audio regions by their anchor, SMPTE
//! positions typed into the Tempo List, and the incoming MTC rate on the MIDI Activity display.
//!
//! The movie's audio is decoded by the system's ffmpeg (as movie.rs) into a stream that a reader
//! thread fills; the audio callback only takes what is ready (silence while it isn't).

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Instant;

use egui::{pos2, vec2, Rect, Sense, Stroke};

use crate::app::App;
use crate::look;

/// Movie project settings keys (Values; only changed values are kept).
pub const VOLUME: &str = "Movie / Audio / Volume:";
/// The movie's embedded audio muted (the Mute button beside Volume).
pub const MUTE: &str = "Movie / Audio / Mute";

/// The movie audio's gain: its Volume, nothing while muted.
pub fn movie_gain(volume: &str, muted: bool) -> f32 {
    if muted { 0.0 } else { volume_gain(volume) }
}
pub const DEVICE: &str = "Movie / Audio / Output:";
/// The Output pop-up's first entry: the project's own output.
pub const SAME_AS_PROJECT: &str = "Same as Project Output";

/// The movie's audio as it plays.
#[derive(Default)]
pub struct Sound {
    stop: Option<Arc<AtomicBool>>,
    gain: Arc<AtomicU32>,
    /// Movie time and clock at the start, to notice locates while playing.
    started: Option<(f64, Instant)>,
    /// A sink on the Output device chosen for the movie (name, sink).
    dev: Option<(String, rodio::OutputStream)>,
    /// The inspector's Movie area is open.
    pub insp_open: bool,
    /// MIDI Activity: the MTC rate shown until then (after a click on MIDI In).
    pub mtc_shown: Option<(String, Instant)>,
}

/// The Volume setting (dB) as a gain.
pub fn volume_gain(db: &str) -> f32 {
    let db: f32 = db.trim().trim_end_matches("dB").trim().parse().unwrap_or(0.0);
    if db <= -96.0 { 0.0 } else { 10f32.powf(db.clamp(-96.0, 6.0) / 20.0) }
}

/// The movie's audio is heard: a movie with audio, playing, and its window or the inspector's
/// Movie area open.
pub fn heard(has_audio: bool, playing: bool, window: bool, insp_open: bool) -> bool {
    has_audio && playing && (window || insp_open)
}

/// Samples of silence before the movie's start (a playhead before it), else where to seek.
pub fn lead_and_seek(movie_t: f64, rate: u32) -> (usize, f64) {
    if movie_t < 0.0 { ((-movie_t * rate as f64).round() as usize * 2, 0.0) } else { (0, movie_t) }
}

struct Pipe {
    rx: mpsc::Receiver<Vec<f32>>,
    buf: Vec<f32>,
    at: usize,
    lead: usize,
    gain: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
}

impl Iterator for Pipe {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.stop.load(Ordering::Relaxed) {
            return None;
        }
        if self.lead > 0 {
            self.lead -= 1;
            return Some(0.0);
        }
        if self.at >= self.buf.len() {
            match self.rx.try_recv() {
                Ok(b) => {
                    self.buf = b;
                    self.at = 0;
                }
                Err(mpsc::TryRecvError::Empty) => return Some(0.0),
                Err(mpsc::TryRecvError::Disconnected) => return None,
            }
            if self.buf.is_empty() {
                return Some(0.0);
            }
        }
        let g = f32::from_bits(self.gain.load(Ordering::Relaxed));
        let v = self.buf[self.at] * g;
        self.at += 1;
        Some(v)
    }
}

impl rodio::Source for Pipe {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        2
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        crate::audio::rate()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}

fn start_pipe(path: &Path, movie_t: f64, gain: Arc<AtomicU32>, stop: Arc<AtomicBool>) -> Option<Pipe> {
    let (lead, seek) = lead_and_seek(movie_t, crate::audio::rate());
    let mut child = Command::new("ffmpeg")
        .args(["-v", "quiet", "-nostdin", "-ss", &format!("{seek:.3}"), "-i"])
        .arg(path)
        .args(["-map", "0:a:0", "-ac", "2", "-ar", &crate::audio::rate().to_string(), "-f", "f32le", "-"])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut out = child.stdout.take()?;
    let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(64);
    let stop2 = stop.clone();
    std::thread::spawn(move || {
        let mut bytes = vec![0u8; 4096 * 4];
        loop {
            if stop2.load(Ordering::Relaxed) {
                break;
            }
            let n = match out.read(&mut bytes) {
                Ok(0) | Err(_) => break,
                Ok(n) => n - n % 4,
            };
            let v: Vec<f32> = bytes[..n].chunks_exact(4).map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect();
            if tx.send(v).is_err() {
                break;
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    });
    Some(Pipe { rx, buf: Vec::new(), at: 0, lead, gain, stop })
}

fn stop_sound(s: &mut Sound) {
    if let Some(f) = s.stop.take() {
        f.store(true, Ordering::Relaxed);
    }
    s.started = None;
}

/// Each frame (from movie::frame): starts, follows and stops the movie's audio.
pub fn frame(app: &mut App) {
    let playing = app.playing();
    let has_audio = app.hub.movie.path.is_some() && app.hub.movie.info.as_ref().is_some_and(|i| !i.audio.is_empty());
    let on = heard(has_audio, playing, app.hub.movie.window, app.hub.movie.sound.insp_open);
    let g = movie_gain(&app.proj.get(VOLUME), app.proj.get(MUTE) == "1");
    app.hub.movie.sound.gain.store(g.to_bits(), Ordering::Relaxed);
    let t = crate::movie::movie_time(app, app.position());
    if !on {
        stop_sound(&mut app.hub.movie.sound);
        return;
    }
    let Some(t) = t else { return };
    // (a locate while playing: start again from there)
    if let Some((t0, at)) = app.hub.movie.sound.started {
        if (t0 + at.elapsed().as_secs_f64() - t).abs() < 0.25 {
            return;
        }
        stop_sound(&mut app.hub.movie.sound);
    }
    if app.automated || std::env::var_os("LG_NOAUDIO").is_some() {
        return;
    }
    let Some(path) = app.hub.movie.path.clone() else { return };
    let stop = Arc::new(AtomicBool::new(false));
    let gain = app.hub.movie.sound.gain.clone();
    let Some(src) = start_pipe(&path, t, gain, stop.clone()) else { return };
    let dev = app.proj.get(DEVICE);
    let s = &mut app.hub.movie.sound;
    if dev.is_empty() || dev == SAME_AS_PROJECT {
        s.dev = None;
        app.output.add_source(src);
    } else {
        if s.dev.as_ref().is_none_or(|d| d.0 != dev) {
            s.dev = open_device(&dev).map(|k| (dev.clone(), k));
        }
        match &s.dev {
            Some((_, sink)) => sink.mixer().add(src),
            None => {
                app.output.add_source(src);
            }
        }
    }
    let s = &mut app.hub.movie.sound;
    s.stop = Some(stop);
    s.started = Some((t, Instant::now()));
}

fn open_device(name: &str) -> Option<rodio::OutputStream> {
    use rodio::cpal::traits::{DeviceTrait, HostTrait};
    let host = crate::audio::host();
    let d = if name == "System Default" { host.default_output_device()? } else { host.output_devices().ok()?.find(|d| d.name().is_ok_and(|x| x == name))? };
    let mut s = rodio::OutputStreamBuilder::from_device(d).ok()?.open_stream().ok()?;
    s.log_on_drop(false);
    Some(s)
}

/// Movie project settings: the movie's audio Volume and Output device.
pub fn settings_rows(app: &mut App, ui: &mut egui::Ui) {
    ui.add_space(6.0);
    ui.label(egui::RichText::new("Movie Audio").font(look::bold(12.0)));
    ui.horizontal(|ui| {
        ui.label("Volume:");
        let mut db: f32 = app.proj.get(VOLUME).trim_end_matches("dB").trim().parse().unwrap_or(0.0);
        if ui.add(egui::Slider::new(&mut db, -96.0..=6.0).suffix(" dB").step_by(0.5)).changed() {
            set(app, VOLUME, if db == 0.0 { None } else { Some(format!("{db}")) });
        }
        // Mute: the movie's own audio silent
        let muted = app.proj.get(MUTE) == "1";
        if ui.add(egui::Button::new("Mute").selected(muted)).on_hover_text("Mute the movie's embedded audio").clicked() {
            set(app, MUTE, (!muted).then(|| "1".to_string()));
        }
    });
    ui.horizontal(|ui| {
        ui.label("Output:");
        let cur = app.proj.get(DEVICE);
        let shown = if cur.is_empty() { SAME_AS_PROJECT.to_string() } else { cur.clone() };
        egui::ComboBox::from_id_salt("movie-audio-dev").selected_text(shown.clone()).show_ui(ui, |ui| {
            let mut list = vec![SAME_AS_PROJECT.to_string()];
            list.extend(crate::prefs::devices(true));
            for d in list {
                if ui.selectable_label(d == shown, &d).clicked() {
                    set(app, DEVICE, (d != SAME_AS_PROJECT).then_some(d));
                }
            }
        });
    });
}

fn set(app: &mut App, k: &str, v: Option<String>) {
    match v {
        Some(v) => app.proj.0.insert(k.to_string(), v),
        None => app.proj.0.remove(k),
    };
    app.dirty = true;
}

/// The inspector's Movie area (only with a movie open): collapsed under a disclosure triangle;
/// open, the picture at the playhead. Returns the next y.
pub fn inspector_area(app: &mut App, ui: &mut egui::Ui, area: Rect, y: f32) -> f32 {
    if app.hub.movie.path.is_none() {
        app.hub.movie.sound.insp_open = false;
        return y;
    }
    let hr = Rect::from_min_size(pos2(area.min.x, y), vec2(area.width(), 32.0));
    let open = app.hub.movie.sound.insp_open;
    let name = app.hub.movie.path.as_ref().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if crate::widgets::disclosure(ui, hr, ui.scope_id().with("insp-movie"), "Movie:", &name, open) {
        app.hub.movie.sound.insp_open = !open;
    }
    let mut y = y + 33.0;
    if app.hub.movie.sound.insp_open {
        let (w, h) = app.hub.movie.info.as_ref().map_or((16.0, 9.0), |i| (i.w.max(1) as f32, i.h.max(1) as f32));
        let pw = area.width() - 16.0;
        let pic = Rect::from_min_size(pos2(area.min.x + 8.0, y), vec2(pw, pw * h / w));
        let p = ui.painter();
        p.rect_filled(pic, 3.0, egui::Color32::BLACK);
        if let Some(tex) = crate::movie::texture(app) {
            p.image(tex.id(), pic, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
        }
        p.rect_stroke(pic, 3.0, Stroke::new(1.0, look::line()), egui::StrokeKind::Inside);
        // (a double-click opens the Movie window)
        if ui.interact(pic, ui.scope_id().with("insp-movie-pic"), Sense::click()).double_clicked() {
            app.hub.movie.window = true;
        }
        y = pic.max.y + 8.0;
    }
    y
}

/// Pickup Clock on audio regions: the region's anchor (not its start) goes to `pos`. The
/// move (ticks) for the earliest selected region, or None if it has no anchor to go by.
pub fn anchor_delta(app: &App, pos: f64, sel: &[(usize, usize)]) -> Option<i64> {
    let p = app.project.as_ref()?;
    let &(t, r) = sel.iter().min_by_key(|(t, r)| p.tracks.get(*t).and_then(|tr| tr.regions.get(*r)).map_or(u32::MAX, |x| x.start))?;
    let rg = p.tracks.get(t)?.regions.get(r)?;
    let ra = app.audio_edit.regions.get(&(t, r))?;
    let rate = crate::audioedit::rate_of(app, &ra.file)? as f64;
    let m = lg_core::timeline::Map::of(p);
    let start_s = m.secs_at(rg.start as f64);
    let anchor_tick = m.tick_at(start_s + ra.anchor as f64 / rate);
    Some((pos - anchor_tick).round() as i64)
}

/// The Tempo List's SMPTE Time typed for an event: the tempo before it changes so that the
/// event's bar sounds at `secs` (what follows keeps its tempo); false if it can't.
pub fn tempo_at_secs(p: &mut lg_core::Project, tick: u32, secs: f64) -> bool {
    let had = p.global.beat_maps.iter().any(|b| b.0 == tick);
    if !lg_core::timeline::beat_map(p, tick, secs) {
        return false;
    }
    // (a typed time is not a beat mapping)
    if !had {
        p.global.beat_maps.retain(|b| b.0 != tick);
    }
    true
}

/// MIDI Activity's upper (MIDI In) part clicked: while MTC comes in, its frame rate is shown.
pub fn midi_in_clicked(app: &mut App) {
    if let Some(r) = app.hub.sync.mtc_rate.filter(|_| crate::syncmidi::receiving(&app.hub.sync)) {
        app.hub.movie.sound.mtc_shown = Some((format!("MTC {} fps", r.name()), Instant::now()));
    }
}

/// What the MIDI In line shows instead of the last message (for 3 seconds after the click).
pub fn midi_in_text(app: &App) -> Option<String> {
    app.hub.movie.sound.mtc_shown.as_ref().filter(|(_, at)| at.elapsed().as_secs_f32() < 3.0).map(|(s, _)| s.clone())
}

/// Auto Range's order: the marquee, else the cycle area, else the selected regions, else the
/// whole movie.
pub fn auto_range(marquee: Option<(f64, f64)>, cycle: Option<(f64, f64)>, regions: Option<(f64, f64)>, whole: (f64, f64)) -> (f64, f64) {
    marquee.or(cycle).or(regions).unwrap_or(whole)
}

#[cfg(test)]
mod tests {
    #[test]
    fn movie_mute() {
        assert_eq!(super::movie_gain("0", true), 0.0);
        assert!(super::movie_gain("0", false) > 0.99);
    }

    use super::*;

    #[test]
    fn movie_audio_heard_only_with_window_or_inspector_area() {
        assert!(!heard(true, true, false, false));
        assert!(heard(true, true, true, false));
        assert!(heard(true, true, false, true));
        assert!(!heard(true, false, true, true));
        assert!(!heard(false, true, true, true));
    }

    #[test]
    fn movie_volume_in_db() {
        assert!((volume_gain("") - 1.0).abs() < 1e-6);
        assert!((volume_gain("-6") - 0.501).abs() < 1e-3);
        assert_eq!(volume_gain("-96"), 0.0);
    }

    #[test]
    fn lead_before_movie_start() {
        assert_eq!(lead_and_seek(-0.5, 48000), (48000, 0.0));
        assert_eq!(lead_and_seek(2.0, 48000), (0, 2.0));
    }

    #[test]
    fn auto_range_prefers_marquee() {
        let w = (0.0, 100.0);
        assert_eq!(auto_range(Some((1.0, 2.0)), Some((3.0, 4.0)), None, w), (1.0, 2.0));
        assert_eq!(auto_range(None, Some((3.0, 4.0)), Some((5.0, 6.0)), w), (3.0, 4.0));
        assert_eq!(auto_range(None, None, Some((5.0, 6.0)), w), (5.0, 6.0));
        assert_eq!(auto_range(None, None, None, w), w);
    }

    #[test]
    fn smpte_time_adjusts_preceding_tempo() {
        let mut p = lg_core::Project::default();
        lg_core::timeline::set_point(&mut p, 0, 120.0);
        lg_core::timeline::set_point(&mut p, 3840, 120.0);
        // bar 2 (3840 ticks at 960 PPQ = 4 beats) at 120 bpm sounds at 2 s; make it 2.5 s
        assert!(tempo_at_secs(&mut p, 3840, 2.5));
        let m = lg_core::timeline::Map::of(&p);
        assert!((m.secs_at(3840.0) - 2.5).abs() < 1e-6);
        assert!((m.bpm_at(0.0) - 96.0).abs() < 1e-6);
        assert!((m.bpm_at(3840.0) - 120.0).abs() < 1e-6);
        assert!(p.global.beat_maps.is_empty());
    }
}
