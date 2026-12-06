//! The sound engine: plays the song's notes and audio regions from the playhead, in time with
//! the tempo. Instruments are a General MIDI SoundFont played natively (rustysynth, the
//! SoundFont the settings name, or the system's), or a small built-in synth when there's none.
//! The engine runs in rodio's mixer thread; the interface reads the playhead from it.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use lg_core::events::PPQ;

/// The engine's sample rate: the project's (Project Settings ▸ Audio ▸ Sample Rate, 44.1 to
/// 192 kHz); the output opens at it, and every instrument, effect, recording and bounce runs at it.
#[cfg(not(test))]
static RATE_NOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(DEFAULT_RATE);
// Tests run side by side: each keeps its own rate, so one opening a 44.1 kHz project can't
// change the timing of another mid-render.
#[cfg(test)]
thread_local! {
    static RATE_NOW: std::cell::Cell<u32> = const { std::cell::Cell::new(DEFAULT_RATE) };
}
pub const DEFAULT_RATE: u32 = 48_000;
/// The sample rates a project can have.
pub const RATES: [u32; 6] = [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

#[cfg(not(test))]
pub fn rate() -> u32 {
    RATE_NOW.load(std::sync::atomic::Ordering::Relaxed)
}
#[cfg(test)]
pub fn rate() -> u32 {
    RATE_NOW.with(|r| r.get())
}

/// Settings ▸ Audio ▸ Devices ▸ Driver (Windows): ASIO, the default, or WASAPI.
static ASIO_WANTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_asio_wanted(on: bool) {
    ASIO_WANTED.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The audio system every device list and stream goes through: on Windows ASIO when it's
/// chosen (the default) and an ASIO driver is installed, otherwise WASAPI; elsewhere the
/// system's own (PipeWire / PulseAudio / ALSA, CoreAudio).
pub fn host() -> rodio::cpal::Host {
    #[cfg(windows)]
    if ASIO_WANTED.load(std::sync::atomic::Ordering::Relaxed) && asio_installed() {
        if let Ok(h) = rodio::cpal::host_from_id(rodio::cpal::HostId::Asio) {
            return h;
        }
    }
    rodio::cpal::default_host()
}

/// The installed ASIO drivers, looked up once before any stream opens: ASIO loads one driver at
/// a time, so while one plays a fresh listing finds only that one.
#[cfg(windows)]
pub fn asio_drivers() -> &'static [String] {
    static ALL: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    ALL.get_or_init(|| {
        use rodio::cpal::traits::{DeviceTrait, HostTrait};
        let Ok(h) = rodio::cpal::host_from_id(rodio::cpal::HostId::Asio) else { return Vec::new() };
        h.devices().map(|d| d.filter_map(|d| d.name().ok()).collect()).unwrap_or_default()
    })
}
#[cfg(not(windows))]
pub fn asio_drivers() -> &'static [String] {
    &[]
}

pub fn asio_installed() -> bool {
    !asio_drivers().is_empty()
}

/// The driver in use, as Settings shows it ("" off Windows).
pub fn driver_in_use() -> &'static str {
    if !cfg!(windows) {
        ""
    } else if ASIO_WANTED.load(std::sync::atomic::Ordering::Relaxed) && asio_installed() {
        "ASIO"
    } else {
        "WASAPI"
    }
}

/// Sets the engine's rate (a supported one; others leave it). True when it changed.
#[cfg(not(test))]
pub fn set_rate(r: u32) -> bool {
    RATES.contains(&r) && RATE_NOW.swap(r, std::sync::atomic::Ordering::Relaxed) != r
}
#[cfg(test)]
pub fn set_rate(r: u32) -> bool {
    RATES.contains(&r) && RATE_NOW.with(|c| c.replace(r)) != r
}

/// A connection to the surround master (Out::Surround / Out::Object), in the render's bus slot.
const SURROUND: usize = usize::MAX;
const BLOCK: usize = 64;

/// The tracks of a block across the cores.
#[path = "partrack.rs"]
pub mod partrack;
/// Plug-ins built outside the engine lock.
#[path = "plugload.rs"]
pub mod plugload;
/// The I/O buffer size in frames when Settings ▸ Audio ▸ Devices hasn't set one (its default; 128, Logic's, crackles on an ordinary laptop under load).
pub const DEFAULT_IO_BUFFER: u32 = 256;

/// One track as the engine plays it.
#[derive(Clone, Debug)]
pub struct PlayTrack {
    /// MIDI channel (9 = drums).
    pub channel: u8,
    pub program: u8,
    /// (start, end, pitch, velocity), sorted by start; song ticks.
    pub notes: Vec<(u32, u32, u8, u8)>,
    /// Audio regions: start tick and stereo samples at crate::audio::rate().
    pub audio: Vec<(u32, Arc<Vec<f32>>)>,
    pub volume: f32,
    pub pan: f32,
    pub mute: bool,
    pub solo: bool,
    /// The channel strip's Channel EQ (None: none on the strip).
    pub eq: Option<crate::eq::Params>,
    /// The instrument plug-in (Logic's name, as the project or the Library gives it) played in
    /// place of the SoundFont when we have a stand-in for it; and the patch name.
    pub instrument: Option<String>,
    /// The instrument's saved settings (Logic's float block), and the Audio FX slots in order:
    /// Logic's plug-in name and its saved settings.
    pub instrument_floats: Vec<f32>,
    /// A sampler-family / Alchemy slot's saved state for its stand-in (units::logic_state).
    pub instrument_state: Option<(lg_synth::logic_state::Kind, std::sync::Arc<Vec<u8>>)>,
    pub inserts: Vec<(String, Vec<f32>)>,
    /// The channel's sends: to which bus, at what gain, before the fader or after it.
    pub sends: Vec<Send>,
    /// Automation the channel follows while playing: volume (gain) and pan lines at song ticks.
    pub auto_volume: Vec<(u32, f32)>,
    pub auto_pan: Vec<(u32, f32)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Send {
    pub bus: usize,
    pub gain: f32,
    pub pre: bool,
}

/// An aux channel strip: what it takes in (a bus), its effects (and which are bypassed), its
/// fader, where its output goes and its own sends.
#[derive(Clone, Debug, PartialEq)]
pub struct AuxBus {
    pub bus: usize,
    pub volume: f32,
    pub pan: f32,
    pub mute: bool,
    pub inserts: Vec<(String, Vec<f32>)>,
    pub bypass: Vec<bool>,
    pub output: Out,
    pub sends: Vec<Send>,
    /// Fader automation (gain lines at song ticks), as a track's: a summing stack main track's lane.
    pub auto_volume: Vec<(u32, f32)>,
}

/// Where a channel strip's output goes (Logic's Output slot).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Out {
    #[default]
    Stereo,
    Bus(usize),
    Off,
    /// Output ▸ Surround: the strip's Surround Panner into the surround master (a bed track
    /// with Dolby Atmos).
    Surround,
    /// The 3D Object Panner: an object track straight to the Dolby Atmos plug-in.
    Object,
    /// Output ▸ Output 3-4, 5-6 …: an output pair of the interface (1 = 3-4) through its own
    /// output channel strip (outstrips.rs).
    Hw(u16),
    /// Output ▸ Mono ▸ Output n: one output of the interface (0 = Output 1), mono strips only.
    HwMono(u16),
}

/// Which strip a plug-in is on (the plug-in windows' handle into the engine).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FxStrip {
    Track(usize),
    Aux(usize),
    Master,
}

/// A track's own plug-ins as the engine runs them (built from PlayTrack::instrument).
#[derive(Default)]
pub struct Units {
    /// What `instrument` was built from (rebuilt when the track's choice changes).
    pub built_for: Option<String>,
    pub instrument: Option<Box<dyn lg_dsp::Instrument>>,
    pub inserts: Vec<Box<dyn lg_dsp::Effect>>,
    /// What `inserts` were built from.
    pub inserts_for: Vec<String>,
    /// Each built insert's place in the strip's insert list (names without a stand-in are
    /// skipped, so the two can differ).
    pub insert_index: Vec<usize>,
}

/// Builds a strip's effects from (Logic name, saved floats); returns them and their places.
fn build_inserts(list: &[(String, Vec<f32>)], tempo: f64) -> (Vec<Box<dyn lg_dsp::Effect>>, Vec<usize>) {
    let mut fx = Vec::new();
    let mut at = Vec::new();
    for (k, (n, floats)) in list.iter().enumerate() {
        // (a name may carry the plug-in format it runs in: stripfmt.rs)
        if let Some(mut e) = crate::stripfmt::build(n, crate::audio::rate() as f32) {
            if !floats.is_empty() {
                e.load_floats(floats);
            }
            e.set_tempo(tempo);
            fx.push(e);
            at.push(k);
        }
    }
    (fx, at)
}

impl Engine {
    /// The track's Channel EQ analyzer (dB per band), for its window.
    pub fn eq_analyzer(&self, t: usize) -> Vec<f32> {
        self.eqs.get(t).and_then(|e| e.as_ref()).map(|e| e.analyzer()).unwrap_or_default()
    }
}

/// Hands each effect with a side chain choice its block (before `run_inserts`).
fn feed_side(u: &mut Units, strip: FxStrip, fx_side: &std::collections::HashMap<(FxStrip, usize), SideSrc>, block: &dyn Fn(SideSrc) -> (Vec<f32>, Vec<f32>)) {
    if fx_side.is_empty() {
        return;
    }
    for (fx, k) in u.inserts.iter_mut().zip(u.insert_index.iter()) {
        if let Some(src) = fx_side.get(&(strip, *k)) {
            let (l, r) = block(*src);
            fx.side_chain(&l, &r);
        }
    }
}

/// Runs a strip's effects (the bypassed ones skipped); the largest gain reduction (dB).
fn run_inserts(u: &mut Units, bypass: &[bool], l: &mut [f32], r: &mut [f32], at: lg_dsp::Transport) -> f32 {
    let mut gr = 0f32;
    for (fx, k) in u.inserts.iter_mut().zip(u.insert_index.iter()) {
        if bypass.get(*k).copied().unwrap_or(false) {
            continue;
        }
        fx.set_transport(at);
        fx.process(l, r);
        gr = gr.max(fx.gain_reduction());
    }
    gr
}

fn strip_latency(u: &Units, bypass: &[bool]) -> usize {
    // (a hosted instrument's reported latency counts too: lg-host)
    u.instrument.as_ref().map_or(0, |i| i.latency()) + u.inserts.iter().zip(u.insert_index.iter()).filter(|(_, k)| !bypass.get(**k).copied().unwrap_or(false)).map(|(fx, _)| fx.latency()).sum::<usize>()
}

/// Where a side chain comes from: another track's sound (after its effects), a bus, or the
/// live input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SideSrc {
    Track(usize),
    Bus(usize),
    Input,
}

/// The side-chain block for `src` (`frames` long; silence when the source has none).
fn side_block(src: SideSrc, side_out: &[(Vec<f32>, Vec<f32>)], buses: &[(Vec<f32>, Vec<f32>)], input: Option<&[f32]>, frames: usize) -> (Vec<f32>, Vec<f32>) {
    let mut l = vec![0f32; frames];
    let mut r = vec![0f32; frames];
    let copy = |l: &mut [f32], r: &mut [f32], (a, b): &(Vec<f32>, Vec<f32>)| {
        let n = frames.min(a.len()).min(b.len());
        l[..n].copy_from_slice(&a[..n]);
        r[..n].copy_from_slice(&b[..n]);
    };
    match src {
        SideSrc::Track(t) => {
            if let Some(x) = side_out.get(t) {
                copy(&mut l, &mut r, x);
            }
        }
        SideSrc::Bus(b) => {
            if let Some(x) = buses.get(b) {
                copy(&mut l, &mut r, x);
            }
        }
        SideSrc::Input => {
            if let Some(inp) = input {
                for f in 0..frames.min(inp.len() / 2) {
                    l[f] = inp[2 * f];
                    r[f] = inp[2 * f + 1];
                }
            }
        }
    }
    (l, r)
}

pub struct Engine {
    pub playing: bool,
    /// The playhead in ticks from bar 1.
    pub pos: f64,
    pub tempo: f64,
    /// Tempo changes (ticks, BPM); empty: `tempo` throughout.
    pub tempo_map: Vec<(u32, f64)>,
    /// Varispeed: the whole project faster or slower (1.0: off), audio pitched with it like
    /// tape (varispeed.rs).
    pub varispeed: f64,
    pub tracks: Vec<PlayTrack>,
    pub cycle: Option<(u32, u32)>,
    pub cycle_on: bool,
    /// The Project End marker (ticks): playback stops there unless cycling or recording
    /// (projend.rs); `ended` tells the app it did.
    pub end: Option<u32>,
    pub ended: bool,
    /// Live Loops cells are playing: at the end the playhead stops (`past_end`, the app shows
    /// it at the end) while the song runs on under the cells.
    pub cells_run: bool,
    pub past_end: bool,
    /// The Project Start (ticks, 0 or before bar 1): the playhead goes no earlier.
    pub start: f64,
    /// The metronome click (K): on every beat, higher on the bar's first (Logic's Klopfgeist).
    pub metronome: bool,
    /// Project Settings ▸ Metronome: what clicks and how it sounds.
    pub click_cfg: ClickCfg,
    /// Beats per bar, for the click's accent.
    pub beats_per_bar: u32,
    /// Quarter notes in a bar (the time signature's numerator over its denominator), for instruments that loop per bar.
    pub bar_quarters: f64,
    click: Option<(f32, f32)>,
    /// The metronome's sounding clicks: frequency, time since struck, level (velocity).
    clicks: Vec<(f32, f32, f32)>,
    pub master: f32,
    /// Peak levels per track (for the meters), decaying.
    pub meters: Vec<f32>,
    pub master_meter: f32,
    /// The SoundFont, and one synthesizer per track playing it (so each track mixes on its own:
    /// volume, pan, mute, its meter).
    pub(crate) sf: Option<Arc<rustysynth::SoundFont>>,
    pub(crate) synths: Vec<Option<rustysynth::Synthesizer>>,
    /// Each track's running EQ (rebuilt when its settings change).
    eqs: Vec<Option<crate::eq::Eq>>,
    voices: Vec<Voice>,
    /// Each track's instrument and effects (our stand-ins for Logic's plug-ins).
    pub units: Vec<Units>,
    /// The aux strips (fed by the sends' buses), their effects as running, their meters.
    pub auxes: Vec<AuxBus>,
    aux_units: Vec<Units>,
    pub aux_meters: Vec<f32>,
    buses: Vec<(Vec<f32>, Vec<f32>)>,
    /// Each track's side-chain source (the plug-in window's Side Chain pop-up): instruments
    /// that listen (EVOC 20 PolySynth, ES1 / ES2's EXT, Sculpture's External object,
    /// Ultrabeat's side-chain oscillator) get its block before they render.
    pub side_src: Vec<Option<SideSrc>>,
    /// Effects' side chains (the plug-in header's Side Chain pop-up), by (strip, insert slot).
    pub fx_side: std::collections::HashMap<(FxStrip, usize), SideSrc>,
    /// Each track's sound after its effects, before the fader (this block's once rendered,
    /// else the block before), and the buses as the last block left them: side-chain sources.
    side_out: Vec<(Vec<f32>, Vec<f32>)>,
    bus_prev: Vec<(Vec<f32>, Vec<f32>)>,
    /// Routing set by the Mixer: each track's output and which of its effects are bypassed;
    /// the Stereo Out's own effects; gain reduction meters (dB); latency compensation on, and
    /// the plan (order, compensating delays) for the current routing.
    pub track_out: Vec<Out>,
    pub track_bypass: Vec<Vec<bool>>,
    pub master_inserts: Vec<(String, Vec<f32>)>,
    pub master_bypass: Vec<bool>,
    master_units: Units,
    pub gr: Vec<f32>,
    pub aux_gr: Vec<f32>,
    pub master_gr: f32,
    pub compensate: bool,
    /// Meters show the level before the fader (Mix ▸ Pre-Fader Metering).
    pub pre_fader_meters: bool,
    /// Per track this block: the input level when its meter shows the input (record-enabled or
    /// input monitoring on: the meter reads before the effects and the fader).
    in_peak: Vec<Option<f32>>,
    /// MIDI Mono Mode notes sounding (mixplus.rs).
    mpe: crate::mixplus::MpeGuard,
    plan_for: Vec<lg_dsp::routing::Node>,
    plan: lg_dsp::routing::Plan,
    edge_delays: Vec<Vec<lg_dsp::routing::StereoDelay>>,
    sounding: Vec<(usize, u8, u8, u32)>,
    /// Project Settings ▸ MIDI ▸ Chase ▸ Notes: notes already under way at a play start or
    /// locate start sounding (syncmidi.rs sets it); and whether the next block must chase.
    pub chase_notes: bool,
    chase_due: bool,
    /// The Chase pane's other boxes (chase.rs).
    pub chase: crate::chase::Chase,
    /// The MIDI channel (0..15) of the live input being played (instruments with a part per channel).
    pub live_channel: u8,
    was_playing: bool,
    pub soundfont: Option<PathBuf>,
    pub error: Option<String>,
    /// Recording: the input, input monitoring, the count-in, the capture (recording.rs).
    pub rec: crate::recording::EngineRec,
    /// Plug-in parameter automation by track (automation.rs).
    pub param_auto: Vec<Vec<crate::automation::ParamLane>>,
    /// The tracks' Arpeggiators for keys played live (arp.rs).
    pub arp: crate::arp::EngineArps,
    /// The tracks' MIDI FX chains and the regions' controllers (midifx.rs).
    pub fx: crate::midifx::EngineFx,
    /// Internal MIDI In: what tracks send to the tracks that take them as their source.
    pub imidi: crate::intmidi::Router,
    /// Tempo curves and signature changes (lg-core timeline): the tempo while playing, the
    /// click's bars and beats.
    pub timeline: lg_core::timeline::Map,
    /// Surround and Spatial Audio (surround.rs): None in a stereo project.
    pub surround: Option<Box<crate::surround::EngineSurround>>,
    /// Input formats, panners, solo-safe, frozen tracks, send modes, Dim, held peaks (mixengine.rs).
    pub ext: crate::mixengine::EngineExt,
    /// Multi-output instruments by track (multiout.rs): the Multi Output instance on, and which
    /// extra output (0 = 3-4) feeds which bus (an aux's input); the extras' buffers.
    pub multi: Vec<(bool, Vec<(usize, usize)>)>,
    multi_buf: Vec<(Vec<f32>, Vec<f32>)>,
    /// Per track: the surround channels of an ES2 / Sculpture on a Surround output this block.
    sur_chans: Vec<Option<Vec<Vec<f32>>>>,
    /// The instrument slot's format per track (instfmt.rs: auto, mono, stereo, surround).
    pub inst_fmt: Vec<u8>,
    /// This block's strips made on the worker pool (partrack.rs).
    par: partrack::Par,
    /// Plug-in builds noted while the app holds the engine (plugload.rs).
    pub(crate) loads: plugload::Loads,
}

#[derive(Clone, Copy)]
struct Voice {
    track: usize,
    pitch: u8,
    phase: f32,
    freq: f32,
    amp: f32,
    env: f32,
    releasing: bool,
    drum: bool,
}

impl Engine {
    pub fn new() -> Engine {
        Engine { playing: false, pos: 0.0, tempo: 120.0, tempo_map: Vec::new(), varispeed: 1.0, tracks: Vec::new(), cycle: None, cycle_on: false, end: None, ended: false, cells_run: false, past_end: false, start: 0.0, metronome: false, click_cfg: ClickCfg::default(), beats_per_bar: 4, click: None, clicks: Vec::new(), master: 1.0, meters: Vec::new(), master_meter: 0.0, sf: None, synths: Vec::new(), eqs: Vec::new(), voices: Vec::new(), units: Vec::new(), auxes: Vec::new(), aux_units: Vec::new(), aux_meters: Vec::new(), buses: Vec::new(), side_src: Vec::new(), fx_side: Default::default(), side_out: Vec::new(), bus_prev: Vec::new(), track_out: Vec::new(), track_bypass: Vec::new(), master_inserts: Vec::new(), master_bypass: Vec::new(), master_units: Units::default(), gr: Vec::new(), aux_gr: Vec::new(), master_gr: 0.0, compensate: true, pre_fader_meters: false, in_peak: Vec::new(), mpe: Default::default(), plan_for: Vec::new(), plan: Default::default(), edge_delays: Vec::new(), sounding: Vec::new(), soundfont: None, error: None, rec: Default::default(), param_auto: Vec::new(), arp: Default::default(), fx: Default::default(), imidi: Default::default(), timeline: Default::default(), chase_notes: true, chase_due: false, chase: Default::default(), live_channel: 0, was_playing: false, surround: None, ext: Default::default(), multi: Vec::new(), multi_buf: Vec::new(), bar_quarters: 4.0, sur_chans: Vec::new(), inst_fmt: Vec::new(), par: Default::default(), loads: Default::default() }
    }

    /// Loads a SoundFont for the instruments (None: the system's General MIDI one, if any).
    pub fn load_soundfont(&mut self, path: Option<&Path>) {
        self.set_soundfont(Engine::read_soundfont(path));
    }

    /// Reads a SoundFont (None: the system's General MIDI one; Ok(None): there is none) without
    /// the engine: an engine the audio thread plays reads it first, then `set_soundfont`.
    pub fn read_soundfont(path: Option<&Path>) -> Result<Option<(PathBuf, Arc<rustysynth::SoundFont>)>, String> {
        let Some(p) = path.map(Path::to_path_buf).or_else(system_soundfont) else { return Ok(None) };
        match std::fs::File::open(&p).map_err(|e| e.to_string()).and_then(|mut f| rustysynth::SoundFont::new(&mut f).map_err(|e| format!("{e:?}"))) {
            Ok(sf) => Ok(Some((p, Arc::new(sf)))),
            Err(e) => Err(format!("SoundFont {}: {e}", p.display())),
        }
    }

    /// Uses what `read_soundfont` read (an error: no SoundFont, and the error shown).
    pub fn set_soundfont(&mut self, read: Result<Option<(PathBuf, Arc<rustysynth::SoundFont>)>, String>) {
        self.sf = None;
        self.synths.clear();
        self.soundfont = None;
        match read {
            Ok(Some((p, sf))) => {
                self.sf = Some(sf);
                self.soundfont = Some(p);
            }
            Ok(None) => return,
            Err(e) => self.error = Some(e),
        }
        self.program_changes();
    }

    /// The SoundFont read now (shared, e.g. with the Browser's previews).
    pub fn soundfont_data(&self) -> Option<Arc<rustysynth::SoundFont>> {
        self.sf.clone()
    }

    /// Uses a SoundFont already read (`path`: where it came from).
    pub fn use_soundfont(&mut self, path: Option<PathBuf>, sf: Arc<rustysynth::SoundFont>) {
        self.synths.clear();
        self.sf = Some(sf);
        self.soundfont = path;
        self.program_changes();
    }

    /// Each track's instrument plug-in: built when the track's choice changes.
    pub fn build_units(&mut self) {
        self.units.resize_with(self.tracks.len(), Units::default);
        self.units.truncate(self.tracks.len());
        // (built now, or after the app lets go of the engine: plugload.rs)
        for i in 0..self.tracks.len() {
            if self.units[i].built_for != self.tracks[i].instrument {
                self.want_instrument(i);
            }
            let changed = self.units[i].inserts_for.len() != self.tracks[i].inserts.len() || self.units[i].inserts_for.iter().zip(&self.tracks[i].inserts).any(|(a, b)| *a != b.0);
            if changed {
                let list = self.tracks[i].inserts.clone();
                self.want_inserts(FxStrip::Track(i), &list);
            }
        }
    }

    /// The pitches the built-in tone voices on `track` are sounding.
    pub(crate) fn voice_pitches(&self, track: usize) -> Vec<u8> {
        self.voices.iter().filter(|v| v.track == track && !v.releasing).map(|v| v.pitch).collect()
    }

    /// A note played live (Musical Typing, a MIDI keyboard) on a track's sound; velocity 0 stops it.
    pub fn live(&mut self, track: usize, pitch: u8, velocity: u8) {
        if track >= self.tracks.len() {
            return;
        }
        // (through the track's MIDI FX when it has some)
        if self.fx.active(track) {
            self.fx.push_live(track, if velocity > 0 { lg_dsp::midifx::Msg::On { ch: 0, pitch, vel: velocity } } else { lg_dsp::midifx::Msg::Off { ch: 0, pitch } });
            return;
        }
        // (through the track's Arpeggiator when it's on)
        if self.arp.active(track) {
            if let Some(a) = self.arp.tracks.get_mut(&track) {
                a.key(pitch, velocity);
            }
            return;
        }
        self.live_note(track, pitch, velocity);
    }

    /// A region note starting at `start` on track `i`'s instrument (false: no instrument): on its
    /// own channel when it has one (MPE: each member channel monophonic, 15 notes at most).
    fn region_note_on(&mut self, i: usize, start: u32, pitch: u8, vel: u8) -> bool {
        self.wake(i);
        let c = self.ext.mpe.note_channel(i, start, pitch);
        let member = match (c, self.units.get(i).and_then(|u| u.instrument.as_ref())) {
            (_, None) => return false,
            (Some(c), Some(ins)) => crate::mpe::is_member(self, i, &**ins, c),
            (None, Some(_)) => false,
        };
        let Some(ins) = self.units.get_mut(i).and_then(|u| u.instrument.as_mut()) else { return false };
        match c {
            Some(c) => {
                if member {
                    for (oc, op) in self.mpe.on(i, c, pitch) {
                        ins.note_off_ch(oc, op);
                    }
                }
                ins.note_on_ch(c, pitch, vel);
            }
            None => ins.note_on(pitch, vel),
        }
        true
    }

    /// A note to the track's instrument (live keys, the Arpeggiator's notes).
    pub fn live_note(&mut self, track: usize, pitch: u8, velocity: u8) {
        if track >= self.tracks.len() {
            return;
        }
        self.wake_key(track, pitch, velocity > 0);
        crate::hmt::live(pitch, velocity > 0);
        // (Internal MIDI In ▸ Instrument Input: what this instrument receives)
        if self.imidi.wants(track, crate::intmidi::Tap::InstrumentInput) {
            let m = if velocity > 0 { lg_dsp::midifx::Msg::On { ch: self.live_channel, pitch, vel: velocity } } else { lg_dsp::midifx::Msg::Off { ch: self.live_channel, pitch } };
            self.imidi.tap(track, crate::intmidi::Tap::InstrumentInput, m, crate::intmidi::now(self));
        }
        let ch = self.tracks[track].channel;
        if let Some(ins) = self.units.get_mut(track).and_then(|u| u.instrument.as_mut()) {
            // (with the channel it came in on: the organ's manuals and pedals)
            let lc = self.live_channel;
            // (MIDI Mono Mode: each member channel monophonic, 15 notes at most)
            // (and MPE member channels of a zone the input set up)
            let member = crate::mixplus::mono_mode_base(&**ins).is_some_and(|b| b != lc) || (ins.takes_mpe() && self.ext.mpe.zones(track).is_member(lc));
            if member {
                if velocity > 0 {
                    for (c, p) in self.mpe.on(track, lc, pitch) {
                        ins.note_off_ch(c, p);
                    }
                } else {
                    self.mpe.off(track, lc, pitch);
                }
            }
            if velocity > 0 { ins.note_on_ch(lc, pitch, velocity) } else { ins.note_off_ch(lc, pitch) }
        } else if crate::mpe::sf_member(self, track, self.live_channel) {
            // (MPE on a SoundFont track: the member channel's note on its own synthesizer)
            let lc = self.live_channel;
            if velocity > 0 { crate::mpe::sf_note_on(self, track, lc, pitch, velocity) } else { crate::mpe::sf_note_off(self, track, lc, pitch) }
        } else if let Some(Some(s)) = self.synths.get_mut(track) {
            // (MPE: a member channel's note on its own SoundFont channel)
            let ch = crate::mpe::soundfont_channel(&self.ext.mpe.zones(track), self.live_channel, ch);
            if velocity > 0 { s.note_on(ch as i32, pitch as i32, velocity as i32) } else { s.note_off(ch as i32, pitch as i32) }
        } else if velocity > 0 {
            self.voices.push(Voice { track, pitch, phase: 0.0, freq: lg_dsp::midi_hz(pitch as f32), amp: velocity as f32 / 127.0 * 0.25, env: 0.0, releasing: false, drum: ch == 9 });
        } else {
            for v in self.voices.iter_mut().filter(|v| v.track == track && v.pitch == pitch) {
                v.releasing = true;
            }
        }
    }

    /// A controller played live (sustain pedal, mod wheel, pitch bend as cc 128).
    pub fn live_control(&mut self, track: usize, cc: u8, value: u16) {
        if self.fx.active(track) {
            let m = if cc == 128 { lg_dsp::midifx::Msg::Bend { ch: 0, val: (value as i32 - 8192) as i16 } } else { lg_dsp::midifx::Msg::Cc { ch: 0, num: cc, val: value.min(127) as u8 } };
            self.fx.push_live(track, m);
            return;
        }
        self.control_out(track, cc, value);
    }

    /// A controller to the track's instrument (after the MIDI FX).
    pub fn control_out(&mut self, track: usize, cc: u8, value: u16) {
        self.wake(track);
        // (effects on the track's strip that follow a controller: an auto wah's pedal)
        if cc < 128 {
            if let Some(u) = self.units.get_mut(track) {
                for fx in u.inserts.iter_mut() {
                    fx.midi_cc(cc, value.min(127) as u8);
                }
            }
        }
        if self.imidi.wants(track, crate::intmidi::Tap::InstrumentInput) {
            let ch = self.live_channel;
            let m = if cc == 128 { lg_dsp::midifx::Msg::Bend { ch, val: (value as i32 - 8192) as i16 } } else { lg_dsp::midifx::Msg::Cc { ch, num: cc, val: value.min(127) as u8 } };
            self.imidi.tap(track, crate::intmidi::Tap::InstrumentInput, m, crate::intmidi::now(self));
        }
        let ch = self.tracks.get(track).map_or(0, |t| t.channel);
        // (MPE: RPN 6 sets up a zone, RPN 0 its bend ranges; the instrument follows)
        let zones = if cc < 128 { self.ext.mpe.controller(track, self.live_channel, cc, value.min(127) as u8) } else { None };
        if let Some(ins) = self.units.get_mut(track).and_then(|u| u.instrument.as_mut()) {
            if let Some(z) = zones {
                ins.mpe_zones(z);
            }
            // with the channel it came in on (MIDI Mono Mode: per-voice bends and controllers)
            let lc = self.live_channel;
            if cc == 128 { ins.pitch_bend_ch(lc, value as i16 - 8192) } else { ins.controller_ch(lc, cc, value as u8) }
        } else if crate::mpe::sf_member(self, track, self.live_channel) {
            let lc = self.live_channel;
            crate::mpe::sf_control(self, track, lc, cc, value);
        } else if let Some(Some(s)) = self.synths.get_mut(track) {
            let zs = self.ext.mpe.zones(track);
            if let Some(z) = zones {
                crate::mpe::soundfont_zones(s, self.tracks.get(track).map_or(0, |t| t.program), z);
            }
            let ch = crate::mpe::soundfont_channel(&zs, self.live_channel, ch);
            if cc == 128 {
                s.process_midi_message(ch as i32, 0xE0, (value & 0x7F) as i32, (value >> 7) as i32);
            } else {
                s.process_midi_message(ch as i32, 0xB0, cc as i32, value as i32);
            }
        }
    }

    /// Another channel message to the track's sound (pressure, poly pressure, program change);
    /// Studio's own instruments don't take these.
    pub fn live_message(&mut self, track: usize, status: u8, d1: u8, d2: u8) {
        self.wake(track);
        if self.imidi.wants(track, crate::intmidi::Tap::InstrumentInput) {
            if let Some(m) = crate::intmidi::msg_from_raw([status & 0xF0 | (self.live_channel & 0x0F), d1, d2]) {
                self.imidi.tap(track, crate::intmidi::Tap::InstrumentInput, m, crate::intmidi::now(self));
            }
        }
        let ch = self.tracks.get(track).map_or(0, |t| t.channel);
        if let Some(ins) = self.units.get_mut(track).and_then(|u| u.instrument.as_mut()) {
            // (a bare status byte: the channel the message came in on, live_channel)
            let c = if status & 0x0F == 0 { self.live_channel } else { status & 0x0F };
            if status & 0xF0 == 0xD0 {
                ins.pressure_ch(c, d1);
            } else if status & 0xF0 == 0xA0 {
                ins.poly_pressure(c, d1, d2);
            }
            return;
        }
        let pc = if status & 0x0F == 0 { self.live_channel } else { status & 0x0F };
        if status & 0xF0 == 0xD0 && crate::mpe::sf_member(self, track, pc) {
            return crate::mpe::sf_control(self, track, pc, 129, d1 as u16);
        }
        if let Some(Some(s)) = self.synths.get_mut(track) {
            // (MPE: a member channel's pressure is its note's level, CC 11 on its own channel)
            let zs = self.ext.mpe.zones(track);
            let c = if status & 0x0F == 0 { self.live_channel } else { status & 0x0F };
            if status & 0xF0 == 0xD0 && zs.is_member(c) && c != 9 {
                s.process_midi_message(c as i32, 0xB0, 11, d1 as i32);
                return;
            }
            s.process_midi_message(ch as i32, status as i32 & 0xF0, d1 as i32, d2 as i32);
        }
    }

    /// The aux strips' effects: built when their lists change.
    fn build_aux_units(&mut self) {
        self.aux_units.resize_with(self.auxes.len(), Units::default);
        self.aux_units.truncate(self.auxes.len());
        let same = |u: &Units, l: &[(String, Vec<f32>)]| u.inserts_for.len() == l.len() && u.inserts_for.iter().zip(l).all(|(a, b)| *a == b.0);
        for a in 0..self.auxes.len() {
            if !same(&self.aux_units[a], &self.auxes[a].inserts) {
                let list = self.auxes[a].inserts.clone();
                self.want_inserts(FxStrip::Aux(a), &list);
            }
        }
        if !same(&self.master_units, &self.master_inserts) {
            let list = self.master_inserts.clone();
            self.want_inserts(FxStrip::Master, &list);
        }
    }

    /// Every strip's running plug-ins (hosting.rs: the hosted ones' editors, state, latency).
    pub(crate) fn all_units_mut(&mut self) -> Vec<(FxStrip, &mut Units)> {
        let mut v: Vec<(FxStrip, &mut Units)> = self.units.iter_mut().enumerate().map(|(i, u)| (FxStrip::Track(i), u)).collect();
        v.extend(self.aux_units.iter_mut().enumerate().map(|(i, u)| (FxStrip::Aux(i), u)));
        v.push((FxStrip::Master, &mut self.master_units));
        v
    }

    fn units_of(&self, s: FxStrip) -> Option<&Units> {
        match s {
            FxStrip::Track(t) => self.units.get(t),
            FxStrip::Aux(a) => self.aux_units.get(a),
            FxStrip::Master => Some(self.surround.as_ref().map_or(&self.master_units, |s| &s.units)),
        }
    }

    fn units_of_mut(&mut self, s: FxStrip) -> Option<&mut Units> {
        match s {
            FxStrip::Track(t) => self.units.get_mut(t),
            FxStrip::Aux(a) => self.aux_units.get_mut(a),
            FxStrip::Master => Some(match self.surround.as_mut() {
                Some(s) => &mut s.units,
                None => &mut self.master_units,
            }),
        }
    }

    /// The running effect in insert `slot` of a strip: its parameters and their values now.
    pub fn effect_params(&self, s: FxStrip, slot: usize) -> Option<(Vec<lg_dsp::Param>, Vec<f32>)> {
        let u = self.units_of(s)?;
        let k = u.insert_index.iter().position(|x| *x == slot)?;
        let fx = &u.inserts[k];
        let params = fx.params().to_vec();
        let values = params.iter().map(|p| fx.get(p.id)).collect();
        Some((params, values))
    }

    /// The running effect's live readouts and one of its curves (for its window).
    pub fn effect_readouts(&self, s: FxStrip, slot: usize, curve: &str) -> (Vec<(&'static str, f32)>, Vec<f32>) {
        let Some(u) = self.units_of(s) else { return (Vec::new(), Vec::new()) };
        let Some(k) = u.insert_index.iter().position(|x| *x == slot) else { return (Vec::new(), Vec::new()) };
        (u.inserts[k].readouts(), if curve.is_empty() { Vec::new() } else { u.inserts[k].curve(curve) })
    }

    pub fn set_effect_param(&mut self, s: FxStrip, slot: usize, id: u32, v: f32) {
        self.wake_strip(s);
        if let Some(u) = self.units_of_mut(s) {
            if let Some(k) = u.insert_index.iter().position(|x| *x == slot) {
                u.inserts[k].set(id, v);
            }
        }
    }

    /// Re-reads an effect's saved floats (Paste, Compare, a setting loaded) without rebuilding.
    pub fn load_effect(&mut self, s: FxStrip, slot: usize, floats: &[f32]) {
        self.wake_strip(s);
        if let Some(u) = self.units_of_mut(s) {
            if let Some(k) = u.insert_index.iter().position(|x| *x == slot) {
                u.inserts[k].load_floats(floats);
            }
        }
    }

    /// The whole mix's plug-in delay (samples) with compensation on.
    pub fn latency(&self) -> usize {
        self.plan.total
    }

    /// The routing as nodes for the planner: tracks first, then the auxes.
    fn route_nodes(&self) -> Vec<lg_dsp::routing::Node> {
        use lg_dsp::routing::{Dest, Node};
        let dest = |o: Out| match o {
            Out::Stereo | Out::Surround | Out::Object | Out::Hw(_) | Out::HwMono(_) => Some(Dest::Master),
            Out::Bus(b) => Some(Dest::Bus(b)),
            Out::Off => None,
        };
        let mut nodes = Vec::with_capacity(self.tracks.len() + self.auxes.len());
        for (i, t) in self.tracks.iter().enumerate() {
            let mut outs: Vec<Dest> = dest(self.track_out.get(i).copied().unwrap_or_default()).into_iter().collect();
            outs.extend(t.sends.iter().map(|s| Dest::Bus(s.bus)));
            // (a multi-output instrument's outputs into their auxes' buses, after the sends)
            if let Some((true, links)) = self.multi.get(i) {
                outs.extend(links.iter().map(|l| Dest::Bus(l.1)));
            }
            let latency = self.units.get(i).map_or(0, |u| strip_latency(u, self.track_bypass.get(i).map_or(&[], |v| v.as_slice())));
            nodes.push(Node { latency, input: None, outs });
        }
        for (a, x) in self.auxes.iter().enumerate() {
            let mut outs: Vec<Dest> = dest(x.output).into_iter().collect();
            outs.extend(x.sends.iter().map(|s| Dest::Bus(s.bus)));
            let latency = self.aux_units.get(a).map_or(0, |u| strip_latency(u, &x.bypass));
            nodes.push(Node { latency, input: Some(x.bus), outs });
        }
        nodes
    }

    /// Plans the routing again when it changed (new delays start silent).
    fn replan(&mut self) {
        let nodes = self.route_nodes();
        let mode = (self.compensate, self.ext.comp_tracks);
        if nodes == self.plan_for && self.plan.delay.len() == nodes.len() && self.ext.plan_mode == mode {
            return;
        }
        self.ext.plan_mode = mode;
        // (Settings ▸ Audio ▸ General ▸ Compensation: All, Audio and Software Instrument Tracks, Off)
        self.plan = if !self.compensate && self.ext.comp_tracks { lg_dsp::routing::plan_tracks(&nodes) } else { lg_dsp::routing::plan(&nodes, self.compensate) };
        self.edge_delays = self.plan.delay.iter().map(|v| v.iter().map(|d| lg_dsp::routing::StereoDelay::new(d.unwrap_or(0))).collect()).collect();
        self.plan_for = nodes;
    }

    /// The track's instrument parameters and values (Smart Controls, the plug-in window).
    pub fn instrument_params(&self, t: usize) -> Option<(Vec<lg_dsp::Param>, Vec<f32>)> {
        let ins = self.units.get(t)?.instrument.as_ref()?;
        let params = ins.params().to_vec();
        let values = params.iter().map(|p| ins.get(p.id)).collect();
        Some((params, values))
    }

    pub fn set_instrument_param(&mut self, t: usize, id: u32, v: f32) {
        self.wake(t);
        if let Some(ins) = self.units.get_mut(t).and_then(|u| u.instrument.as_mut()) {
            ins.set(id, v);
        }
    }

    /// Each track's synthesizer, with the track's sound on its channel.
    pub fn program_changes(&mut self) {
        self.wake_all();
        self.build_units();
        self.build_aux_units();
        let Some(sf) = self.sf.clone() else {
            self.synths.clear();
            return;
        };
        self.synths.resize_with(self.tracks.len(), || None);
        for i in 0..self.tracks.len() {
            if self.synths[i].is_none() && !self.want_synth(i, &sf) {
                continue;
            }
            let (ch, program) = (self.tracks[i].channel, self.tracks[i].program);
            if let Some(s) = &mut self.synths[i] {
                s.process_midi_message(ch as i32, 0xC0, program as i32, 0);
                // (MPE: the member channels play the program too)
                let z = self.ext.mpe.zones(i);
                if z.any() {
                    crate::mpe::soundfont_zones(s, program, z);
                }
            }
        }
    }

    pub fn has_soundfont(&self) -> bool {
        self.sf.is_some()
    }

    /// Stops every sounding note (stop, jump, cycle).
    pub fn all_off(&mut self) {
        self.wake_all();
        for s in self.synths.iter_mut().flatten() {
            s.note_off_all(false);
        }
        // (a track asleep has no note sounding or held: its 128 note-offs, a millisecond across
        // a big project with the engine held, are skipped; the sustain pedal is let go anyway)
        for (i, u) in self.units.iter_mut().enumerate() {
            if let Some(ins) = u.instrument.as_mut() {
                if !self.par.quiet.asleep.get(i).copied().unwrap_or(false) {
                    for p in 0..128u8 {
                        ins.note_off(p);
                    }
                }
                ins.controller(64, 0);
            }
        }
        self.sounding.clear();
        self.mpe = Default::default();
        self.fx.reset_all();
        for v in &mut self.voices {
            v.releasing = true;
        }
    }

    pub fn locate(&mut self, ticks: f64) {
        self.all_off();
        self.pos = ticks.max(self.start.min(0.0));
        self.past_end = false;
        self.chase_due = true;
    }

    fn audible(&self, i: usize) -> bool {
        crate::mixengine::audible(self, i)
    }

    /// Renders one block of stereo frames into `out` (interleaved).
    pub(crate) fn render(&mut self, out: &mut [f32]) {
        let frames = out.len() / 2;
        out.fill(0.0);
        if self.meters.len() != self.tracks.len() {
            self.meters = vec![0.0; self.tracks.len()];
        }
        let bpm = if self.timeline.points.is_empty() { self.tempo_map.iter().rev().find(|t| t.0 as f64 <= self.pos).map_or(self.tempo, |t| t.1) } else { self.timeline.bpm_at(self.pos) };
        let vs = if self.varispeed > 0.0 { self.varispeed } else { 1.0 };
        let tps = bpm / 60.0 * PPQ as f64 / crate::audio::rate() as f64 * vs;
        // the Arpeggiators' steps for keys held live
        if !self.arp.tracks.is_empty() {
            let song = self.playing.then(|| (self.pos, self.pos + tps * frames as f64, PPQ));
            for (t, p, v) in self.arp.tick(frames, crate::audio::rate() as f64, bpm, song) {
                self.live_note(t, p, v);
            }
        }
        // recording: the input for this block; a count-in before bar 1 holds the playhead
        self.rec.side_listen = self.side_src.iter().any(|s| *s == Some(SideSrc::Input)) || self.fx_side.values().any(|s| *s == SideSrc::Input) || lg_fx::io_util::active();
        let input = self.rec.input(frames);
        // (the I/O utilities: this block's hardware input, and their sends start silent)
        lg_fx::io_util::begin_block(input.as_deref(), frames);
        let held = self.playing && self.rec.hold(frames, tps, self.beats_per_bar, &mut self.click);
        let was = self.was_playing;
        self.was_playing = self.playing && !held;
        if !self.playing {
            self.chase_due = false;
        }

        // MIDI tapped in the last block plays on the receiving tracks (Internal MIDI In)
        crate::intmidi::deliver(self);
        // the MIDI FX and the regions' controllers for this block
        if !self.fx.chains.is_empty() || self.fx.controls.iter().any(|c| !c.is_empty()) {
            let audible: Vec<bool> = (0..self.tracks.len()).map(|i| self.audible(i)).collect();
            let span = (self.playing && !held).then(|| (self.pos, self.pos + tps * frames as f64));
            crate::midifx::render(self, span, tps * frames as f64, bpm, &audible);
        }
        if self.playing && !held {
            let from = self.pos;
            let to = from + tps * frames as f64;
            // notes ending in this block
            let mut ended = Vec::new();
            self.sounding.retain(|&(t, ch, pitch, end)| {
                if (end as f64) < to {
                    ended.push((t, ch, pitch, end));
                    false
                } else {
                    true
                }
            });
            for (t, ch, pitch, end) in ended {
                if self.imidi.wants(t, crate::intmidi::Tap::InstrumentInput) {
                    self.imidi.tap(t, crate::intmidi::Tap::InstrumentInput, lg_dsp::midifx::Msg::Off { ch: 0, pitch }, end as f64);
                }
                // (an MPE note: its own channel, its release velocity first)
                let meta = self.ext.mpe.note_end(t, end, pitch);
                if let Some(ins) = self.units.get_mut(t).and_then(|u| u.instrument.as_mut()) {
                    match meta {
                        Some((c, rel)) => {
                            if rel > 0 {
                                ins.release_velocity_ch(c, pitch, rel);
                            }
                            ins.note_off_ch(c, pitch);
                            self.mpe.off(t, c, pitch);
                        }
                        None => ins.note_off(pitch),
                    }
                } else if let Some((c, rel)) = meta.filter(|m| crate::mpe::sf_member(self, t, m.0)) {
                    // (an MPE note on a SoundFont track: its own synthesizer, its lift)
                    if rel > 0 {
                        self.ext.mpe.sf_lift = Some((t, c, pitch, rel));
                    }
                    crate::mpe::sf_note_off(self, t, c, pitch);
                } else if let Some(Some(s)) = self.synths.get_mut(t) {
                    let c = meta.map_or(ch, |m| crate::mpe::soundfont_channel(&self.ext.mpe.zones(t), m.0, ch));
                    s.note_off(c as i32, pitch as i32);
                }
                for v in self.voices.iter_mut().filter(|v| v.track == t && v.pitch == pitch) {
                    v.releasing = true;
                }
            }
            // chase: notes begun before a play start or locate sound from here (Chase ▸ Notes)
            let chase_now = self.chase_due || !was;
            let notes_now = chase_now && {
                let audible: Vec<bool> = (0..self.tracks.len()).map(|i| self.audible(i)).collect();
                crate::chase::run(self, from, &audible)
            };
            if notes_now && self.chase_notes {
                for i in 0..self.tracks.len() {
                    if !self.audible(i) || !crate::chase::notes_wanted(&self.chase, i) {
                        continue;
                    }
                    let ch = self.tracks[i].channel;
                    let under: Vec<(u32, u32, u8, u8)> = self.tracks[i].notes.iter().filter(|n| (n.0 as f64) < from && (n.1 as f64) > from + 1.0).copied().collect();
                    for (s, e, pitch, vel) in under {
                        self.wake(i);
                        if self.region_note_on(i, s, pitch, vel) {
                            // (an instrument: on the note's own channel)
                        } else if let Some(Some(sy)) = self.synths.get_mut(i) {
                            sy.note_on(ch as i32, pitch as i32, vel as i32);
                        }
                        self.sounding.push((i, ch, pitch, e));
                    }
                }
            }
            self.chase_due = false;
            // Hermode Tuning (hmt.rs): the chord sounding with this block's notes retunes them
            if crate::hmt::active() {
                let mut mask = 0u16;
                for (i, t) in self.tracks.iter().enumerate() {
                    if t.channel == 9 || !self.audible(i) {
                        continue;
                    }
                    for n in t.notes.iter().filter(|n| (n.0 as f64) < to && (n.1 as f64) > from) {
                        mask |= 1 << (n.2 % 12);
                    }
                }
                crate::hmt::block(mask);
            }
            // notes starting in this block
            for i in 0..self.tracks.len() {
                if !self.audible(i) || self.fx.active(i) {
                    continue;
                }
                let t = &self.tracks[i];
                let (ch, drum) = (t.channel, t.channel == 9);
                let starts: Vec<(u32, u32, u8, u8)> = t.notes.iter().filter(|n| (n.0 as f64) >= from && (n.0 as f64) < to).copied().collect();
                for (s, e, pitch, vel) in starts {
                    self.wake(i);
                    if self.imidi.wants(i, crate::intmidi::Tap::InstrumentInput) {
                        self.imidi.tap(i, crate::intmidi::Tap::InstrumentInput, lg_dsp::midifx::Msg::On { ch: 0, pitch, vel }, s as f64);
                    }
                    if self.region_note_on(i, s, pitch, vel) {
                        // (an instrument: on the note's own channel)
                    } else if let Some(c) = self.ext.mpe.note_channel(i, s, pitch).filter(|c| crate::mpe::sf_member(self, i, *c)) {
                        crate::mpe::sf_note_on(self, i, c, pitch, vel);
                    } else if let Some(Some(sy)) = self.synths.get_mut(i) {
                        let c = self.ext.mpe.note_channel(i, s, pitch).map_or(ch, |m| crate::mpe::soundfont_channel(&self.ext.mpe.zones(i), m, ch));
                        sy.note_on(c as i32, pitch as i32, vel as i32);
                    } else {
                        self.voices.push(Voice { track: i, pitch, phase: 0.0, freq: lg_dsp::midi_hz(pitch as f32), amp: vel as f32 / 127.0 * 0.25, env: 0.0, releasing: false, drum });
                    }
                    self.sounding.push((i, ch, pitch, e));
                }
            }
            // the click: a bar, beat or division line crossed in this block (Project Settings ▸
            // Metronome: Simple mode clicks as the Metronome button says everywhere; else Click
            // while playing is the button, Click while recording / Only during count-in rule
            // recording)
            let cc = self.click_cfg;
            let counting = self.rec.click_forced(from);
            let want = if cc.simple {
                self.metronome || counting
            } else if counting {
                cc.while_recording
            } else if self.rec.capturing {
                cc.while_recording && !cc.only_count_in
            } else {
                self.metronome
            };
            if want {
                let div = PPQ as f64 / 4.0;
                let next = (from / div).ceil() * div;
                if next < to {
                    // (before bar 1, from a Project Start moved earlier: counted back from bar 1)
                    let n = (next / div).round() as i64;
                    // (signature changes: beats and bars from the signature map)
                    let (on_beat, bar, group) = if self.timeline.points.is_empty() || next < 0.0 {
                        let on_beat = n.rem_euclid(4) == 0;
                        (on_beat, on_beat && n.div_euclid(4).rem_euclid(self.beats_per_bar.max(1) as i64) == 0, false)
                    } else {
                        let (b, start, sig) = self.timeline.bar_of(next as u32);
                        let beat = lg_core::timeline::Map::beat_len(sig);
                        let off = next as u32 - start;
                        // (a composite meter's hand-set Beat Grouping, 3+2+2…; else compound
                        // meters, 6/8 9/8 12/8…: beats grouped in threes)
                        let sig_bar = self.timeline.sigs.iter().rev().find(|s| s.0 <= b).map_or(0, |s| s.0);
                        let group = match lg_core::sigopts::group_line(&self.ext.click_groups, sig_bar, off / beat.max(1)) {
                            Some(g) => g && off % beat == 0,
                            None => sig.1 >= 8 && sig.0 > 3 && sig.0 % 3 == 0 && off % (3 * beat) == 0,
                        };
                        (off % beat == 0, start == next as u32, group)
                    };
                    for k in cc.levels(bar, group, on_beat) {
                        let f = lg_dsp::midi_hz(cc.notes[k] as f32);
                        self.clicks.push((f, 0.0, cc.vels[k] as f32 / 112.0));
                    }
                }
            }
            self.pos = to;
            self.rec.capture(from, tps, input.as_deref());
            if !self.rec.capturing {
                self.rec.flash.take(from, tps, input.as_deref(), !was);
            }
            if let (true, true, Some((a, b))) = (self.cycle_on, self.ext.skip_cycle, self.cycle) {
                // Skip Cycle: playing into the range jumps to its end
                if b > a && from < a as f64 && self.pos >= a as f64 && self.pos < b as f64 {
                    self.all_off();
                    self.pos = b as f64 + (self.pos - a as f64);
                }
            } else if let (true, Some((a, b))) = (self.cycle_on, self.cycle) {
                if b > a && self.pos >= b as f64 {
                    self.all_off();
                    self.pos = crate::settings11::cycle_wrap_pos(a, b, self.pos);
                    self.rec.wrapped();
                    self.rec.flash.wrapped();
                    // (Chase on cycle jump)
                    if self.chase.cfg.on_cycle_jump {
                        self.chase_due = true;
                        self.chase.jump = true;
                    }
                }
            }
            // the Project End marker: playback stops there (cycling loops first; recording
            // runs on and moves the end, projend.rs)
            let cycling = self.cycle_on && !self.ext.skip_cycle && self.cycle.is_some_and(|(a, b)| b > a);
            if let Some(end) = self.end.filter(|_| !cycling && !self.rec.capturing && self.playing) {
                if self.pos >= end as f64 && self.cells_run {
                    self.past_end = true;
                } else if self.pos >= end as f64 {
                    self.pos = end as f64;
                    self.playing = false;
                    self.all_off();
                    self.ended = true;
                }
            }
        }
        // each strip in the routing's order (lg_dsp::routing): a track makes its sound (its
        // synthesizer and audio regions) and runs its EQ, an aux takes its bus; then the effects
        // (bypassed ones skipped), the fader and pan (equal power); then each connection (the
        // output, the sends) through its compensating delay into its bus or the Stereo Out
        let n_tracks = self.tracks.len();
        self.eqs.resize_with(n_tracks, || None);
        self.replan();
        let start_tick = if self.playing && !held { self.pos - tps * frames as f64 } else { self.pos };
        let at = lg_dsp::Transport { beats: start_tick / PPQ as f64, bpm, playing: self.playing && !held };
        let n_aux = self.auxes.len();
        self.aux_meters.resize(n_aux, 0.0);
        self.gr.resize(n_tracks, 0.0);
        self.aux_gr.resize(n_aux, 0.0);
        let top_bus = self.plan_for.iter().flat_map(|n| n.input.into_iter().chain(n.outs.iter().filter_map(|d| match d {
            lg_dsp::routing::Dest::Bus(b) => Some(*b),
            lg_dsp::routing::Dest::Master => None,
        }))).max();
        if let Some(b) = top_bus {
            if self.buses.len() <= b {
                self.buses.resize_with(b + 1, || (Vec::new(), Vec::new()));
            }
        }
        for (bl, br) in &mut self.buses {
            bl.clear();
            bl.resize(frames, 0.0);
            br.clear();
            br.resize(frames, 0.0);
        }
        if let Some(s) = self.surround.as_mut() {
            s.begin(frames, start_tick, tps, self.playing && !held, &self.tracks);
        }
        let mut l = vec![0f32; frames];
        let mut r = vec![0f32; frames];
        let mut el = vec![0f32; frames];
        let mut er = vec![0f32; frames];
        let order = self.plan.order.clone();
        self.side_out.resize_with(n_tracks, || (Vec::new(), Vec::new()));
        self.side_src.resize(n_tracks, None);
        // (Settings ▸ Audio ▸ General ▸ Sample Accurate Automation, sampleacc.rs)
        let sa_mode = crate::sampleacc::mode();
        // (the tracks' sounds made across the cores first, then each aux's effects once the
        // tracks are in: partrack.rs; the tracks run before the auxes, each in the plan's order)
        let mut order = order;
        order.sort_by_key(|&nd| nd >= n_tracks);
        let aux_at = order.iter().position(|&nd| nd >= n_tracks);
        partrack::plan_sleep(self);
        partrack::tracks(self, frames, at, start_tick, tps, vs, self.playing && !held, sa_mode);
        self.par.aux.clear();
        for (oi, node) in order.into_iter().enumerate() {
            if Some(oi) == aux_at {
                partrack::plan_aux_sleep(self);
                partrack::auxes(self, frames, at);
            }
            l.fill(0.0);
            r.fill(0.0);
            let mut gain_ramp: Option<(Vec<f32>, Vec<f32>)> = None;
            let (gl, gr, vol, sends, output) = if node < n_tracks {
                let i = node;
                // (asleep: silent, not made at all; else maybe made on the pool, as below: partrack.rs)
                let asleep = self.par.quiet.asleep.get(i).copied().unwrap_or(false);
                let pre = if asleep { Some((true, self.audible(i), 0.0)) } else { self.par.track.get(i).copied().flatten() };
                if let Some((p_any, p_audible, p_gr)) = pre {
                    if let Some(c) = self.sur_chans.get_mut(i) {
                        *c = None;
                    }
                    if let Some((a, b)) = self.side_out.get_mut(i) {
                        a.clear();
                        a.resize(frames, 0.0);
                        b.clear();
                        b.resize(frames, 0.0);
                    }
                    if let Some((pl, pr)) = self.par.bufs.get(i).filter(|_| !asleep) {
                        l.copy_from_slice(pl);
                        r.copy_from_slice(pr);
                    }
                    if self.in_peak.len() <= i {
                        self.in_peak.resize(i + 1, None);
                    }
                    self.in_peak[i] = crate::mixplus::input_peak(&self.rec.metered, i, input.as_deref());
                    if !p_any || !p_audible {
                        partrack::note_track(self, i, &l, &r);
                        continue;
                    }
                    if self.units.get(i).is_some() {
                        self.gr[i] = self.gr[i].max(p_gr);
                    }
                    if let Some((a, b)) = self.side_out.get_mut(i) {
                        a.copy_from_slice(&l);
                        b.copy_from_slice(&r);
                    }
                    partrack::note_track(self, i, &l, &r);
                } else {
                    if self.playing {
                        if let (Some(lanes), Some(u)) = (self.param_auto.get(i).filter(|l| !l.is_empty()), self.units.get_mut(i)) {
                            crate::automation::apply_params(lanes, u, start_tick);
                        }
                    }
                    let mut any = false;
                    if let Some(c) = self.sur_chans.get_mut(i) {
                        *c = None;
                    }
                    let side = self.side_src.get(i).copied().flatten().filter(|s| *s != SideSrc::Track(i)).map(|s| side_block(s, &self.side_out, &self.bus_prev, input.as_deref(), frames));
                    if let Some((a, b)) = self.side_out.get_mut(i) {
                        a.clear();
                        a.resize(frames, 0.0);
                        b.clear();
                        b.resize(frames, 0.0);
                    }
                    if let Some(ins) = self.units.get_mut(i).and_then(|u| u.instrument.as_mut()) {
                        if let Some((sl, sr)) = &side {
                            ins.side_chain(sl, sr);
                        }
                        ins.set_transport(at);
                        if let Some(d) = ins.as_any_mut().and_then(|a| a.downcast_mut::<lg_synth::drums::StudioDrumKit>()) {
                            d.set_meter(self.bar_quarters);
                        }
                        match self.multi.get(i) {
                            // (Multi Output: outputs 1-2 on this strip, the others straight into
                            // their auxes' buses, before this strip's effects and fader)
                            Some((true, links)) => {
                                ins.set_multi_output(true);
                                let n_out = ins.extra_outputs().len();
                                self.multi_buf.resize_with(n_out, Default::default);
                                for (a, b) in &mut self.multi_buf[..n_out] {
                                    a.clear();
                                    a.resize(frames, 0.0);
                                    b.clear();
                                    b.resize(frames, 0.0);
                                }
                                ins.render_outs(&mut l, &mut r, &mut self.multi_buf[..n_out]);
                                for &(o, bus) in links {
                                    if let (Some((xl, xr)), Some((bl, br))) = (self.multi_buf.get(o), self.buses.get_mut(bus)) {
                                        for f in 0..frames {
                                            bl[f] += xl[f];
                                            br[f] += xr[f];
                                        }
                                    }
                                }
                            }
                            _ => {
                                ins.set_multi_output(false);
                                // (ES2 / Sculpture on a Surround output: rendered into the bed)
                                // (a mono or stereo instance on a Surround output: rendered as such, instfmt.rs)
                                let fmt = self.inst_fmt.get(i).copied().unwrap_or(crate::instfmt::AUTO);
                                let bed = self.surround.as_ref().filter(|_| matches!(self.track_out.get(i), Some(Out::Surround)) && matches!(fmt, crate::instfmt::AUTO | crate::instfmt::SURROUND)).map(|s| s.bed);
                                let sur = bed.and_then(|f| crate::surround_inst::render(&mut **ins, f, &mut l, &mut r));
                                if sur.is_none() {
                                    ins.render(&mut l, &mut r);
                                    if fmt == crate::instfmt::MONO {
                                        crate::instfmt::fold_mono(&mut l, &mut r);
                                    }
                                }
                                self.sur_chans.resize_with(n_tracks.max(i + 1), || None);
                                self.sur_chans[i] = sur;
                            }
                        }
                        // (Internal MIDI In ▸ Instrument Output: MIDI the plug-in sent this block)
                        if ins.sends_midi() {
                            let mut out = Vec::new();
                            ins.take_midi_out(&mut out);
                            if self.imidi.wants(i, crate::intmidi::Tap::InstrumentOutput) {
                                for m in out.into_iter().filter_map(crate::intmidi::msg_from_raw) {
                                    self.imidi.tap(i, crate::intmidi::Tap::InstrumentOutput, m, start_tick);
                                }
                            }
                        }
                        any = true;
                    } else if let Some(Some(sy)) = self.synths.get_mut(i) {
                        sy.render(&mut l, &mut r);
                        // (MPE notes on their own synthesizers: slide and lift)
                        if self.ext.mpe.sf.keys().any(|k| k.0 == i) {
                            crate::mpe::sf_render(self, i, &mut l, &mut r);
                        }
                        any = true;
                    }
                    if self.playing {
                        for (at, samples) in &self.tracks[i].audio {
                            for k in 0..frames {
                                let tick = start_tick + k as f64 * tps - *at as f64;
                                if tick < 0.0 {
                                    continue;
                                }
                                if vs == 1.0 {
                                    // (normal speed: the file's own samples, unchanged)
                                    let frame = (tick / tps) as usize;
                                    if 2 * frame + 1 >= samples.len() {
                                        break;
                                    }
                                    l[k] += samples[2 * frame];
                                    r[k] += samples[2 * frame + 1];
                                } else {
                                    // (Varispeed: read faster or slower, the pitch with it)
                                    let fpos = tick / (tps / vs);
                                    let frame = fpos as usize;
                                    if 2 * frame + 3 >= samples.len() {
                                        break;
                                    }
                                    let f = (fpos - frame as f64) as f32;
                                    l[k] += samples[2 * frame] * (1.0 - f) + samples[2 * frame + 2] * f;
                                    r[k] += samples[2 * frame + 1] * (1.0 - f) + samples[2 * frame + 3] * f;
                                }
                                any = true;
                            }
                        }
                    }
                    if self.in_peak.len() <= i {
                        self.in_peak.resize(i + 1, None);
                    }
                    self.in_peak[i] = crate::mixplus::input_peak(&self.rec.metered, i, input.as_deref());
                    if self.rec.monitor(i, input.as_deref(), &mut l, &mut r) {
                        any = true;
                    }
                    // (a frozen track's freeze file; the strip's input format, phase and gain)
                    if self.ext.source(i, self.playing && !held, start_tick, tps, &mut l, &mut r) {
                        any = true;
                    }
                    if !any || !self.audible(i) {
                        partrack::note_track(self, i, &l, &r);
                        continue;
                    }
                    match (&self.tracks[i].eq, &mut self.eqs[i]) {
                        (Some(p), Some(e)) => {
                            if e.params != *p {
                                e.set(*p);
                            }
                            e.process(&mut l, &mut r);
                        }
                        (Some(p), slot) => {
                            let mut e = crate::eq::Eq::new(*p);
                            e.process(&mut l, &mut r);
                            *slot = Some(e);
                        }
                        (None, slot) => *slot = None,
                    }
                    let bypass = self.track_bypass.get(i).cloned().unwrap_or_default();
                    let lat: Vec<(usize, usize)> = self.units.get(i).map(|u| u.inserts.iter().zip(u.insert_index.iter()).map(|(fx, k)| (*k, fx.latency())).collect()).unwrap_or_default();
                    let bypass = self.ext.bypass(i, bypass, &lat);
                    if let Some(u) = self.units.get_mut(i) {
                        let (so, bp, inp) = (&self.side_out, &self.bus_prev, input.as_deref());
                        feed_side(u, FxStrip::Track(i), &self.fx_side, &|src| side_block(src, so, bp, inp, frames));
                        // (with plug-in formats: the strip turns surround after a "to surround" one)
                        self.sur_chans.resize_with(self.sur_chans.len().max(i + 1), || None);
                        let bed = self.surround.as_ref().map(|s| s.bed);
                        // (sample-accurate plug-in parameters: the effects run in slices, each with
                        // its automation values, sampleacc.rs)
                        let lanes = self.param_auto.get(i).filter(|l| self.playing && !l.is_empty());
                        let parts = crate::sampleacc::slices(sa_mode, lanes.is_some() && self.sur_chans[i].is_none(), frames);
                        let g = match lanes {
                            Some(lanes) if parts.len() > 1 => {
                                let mut g = 0f32;
                                for (a, b) in parts {
                                    let t = start_tick + a as f64 * tps;
                                    crate::automation::apply_params(lanes, u, t);
                                    let at2 = lg_dsp::Transport { beats: t / PPQ as f64, ..at };
                                    g = g.max(crate::stripfmt::run(u, &bypass, &mut l[a..b], &mut r[a..b], at2, &mut self.sur_chans[i], bed));
                                }
                                g
                            }
                            _ => crate::stripfmt::run(u, &bypass, &mut l, &mut r, at, &mut self.sur_chans[i], bed),
                        };
                        self.gr[i] = self.gr[i].max(g);
                    }
                    if let Some((a, b)) = self.side_out.get_mut(i) {
                        a.copy_from_slice(&l);
                        b.copy_from_slice(&r);
                    }
                    partrack::note_track(self, i, &l, &r);
                }
                let (mut vol, mut pan) = (self.tracks[i].volume, self.tracks[i].pan.clamp(-1.0, 1.0));
                if self.playing {
                    if let Some(v) = crate::automation::curve_at(&self.tracks[i].auto_volume, start_tick) {
                        vol = v;
                    }
                    if let Some(v) = crate::automation::curve_at(&self.tracks[i].auto_pan, start_tick) {
                        pan = v.clamp(-1.0, 1.0);
                    }
                    gain_ramp = crate::sampleacc::ramp(sa_mode, &self.tracks[i].auto_volume, &self.tracks[i].auto_pan, start_tick, tps, frames);
                }
                // (to surround: the Surround Panner pans, the fader only sets the level)
                let surround = matches!(self.track_out.get(i), Some(Out::Surround | Out::Object));
                if surround {
                    pan = 0.0;
                }
                let (gl, gr) = self.ext.pan(i, n_tracks, vol, pan, surround, &mut l, &mut r);
                (gl, gr, vol, self.tracks[i].sends.clone(), self.track_out.get(i).copied().unwrap_or_default())
            } else {
                let ai = node - n_tracks;
                let aux = self.auxes[ai].clone();
                if let Some(g) = self.par.aux.get(ai).copied().flatten() {
                    // (its effects run on the pool: partrack.rs)
                    if let Some((pl, pr)) = self.par.aux_bufs.get(ai) {
                        l.copy_from_slice(pl);
                        r.copy_from_slice(pr);
                    }
                    self.sur_chans.resize_with(self.sur_chans.len().max(node + 1), || None);
                    self.sur_chans[node] = None;
                    self.aux_gr[ai] = self.aux_gr[ai].max(g);
                } else {
                    if let Some((bl, br)) = self.buses.get(aux.bus) {
                        l.copy_from_slice(bl);
                        r.copy_from_slice(br);
                    }
                    if self.par.quiet.aux_asleep.get(ai).copied().unwrap_or(false) {
                        // (asleep: a silent bus, the tails long gone; partrack.rs)
                        self.sur_chans.resize_with(self.sur_chans.len().max(node + 1), || None);
                        self.sur_chans[node] = None;
                    } else if let Some(u) = self.aux_units.get_mut(ai) {
                        let (so, bp, inp) = (&self.side_out, &self.bus_prev, input.as_deref());
                        feed_side(u, FxStrip::Aux(ai), &self.fx_side, &|src| side_block(src, so, bp, inp, frames));
                        self.sur_chans.resize_with(self.sur_chans.len().max(node + 1), || None);
                        self.sur_chans[node] = None;
                        let bed = self.surround.as_ref().map(|s| s.bed);
                        let g = crate::stripfmt::run(u, &aux.bypass, &mut l, &mut r, at, &mut self.sur_chans[node], bed);
                        self.aux_gr[ai] = self.aux_gr[ai].max(g);
                    }
                }
                partrack::note_aux(self, ai, &l, &r);
                if aux.mute {
                    continue;
                }
                let surround = matches!(aux.output, Out::Surround | Out::Object);
                let apan = if surround { 0.0 } else { aux.pan.clamp(-1.0, 1.0) };
                if let Some(x) = self.ext.auxes.get(ai) {
                    x.format.apply(&mut l, &mut r);
                }
                let mut avol = aux.volume;
                if self.playing {
                    if let Some(v) = crate::automation::curve_at(&aux.auto_volume, start_tick) {
                        avol = v;
                    }
                    gain_ramp = crate::sampleacc::ramp(sa_mode, &aux.auto_volume, &[], start_tick, tps, frames);
                }
                let (gl, gr) = self.ext.pan(node, n_tracks, avol, apan, surround, &mut l, &mut r);
                (gl, gr, avol, aux.sends, aux.output)
            };
            // the connections, in route_nodes' order: the output (unless off), then the sends
            // (a send: Post Fader before the panner, Post Pan after it, Independent Pan with its
            // own; a bypassed one keeps its place in the plan and stays silent)
            let mut conns: Vec<(Option<usize>, f32, f32, bool)> = Vec::new();
            match output {
                Out::Stereo => conns.push((None, gl, gr, false)),
                Out::Bus(b) => conns.push((Some(b), gl, gr, false)),
                Out::Off => {}
                Out::Surround | Out::Object => conns.push((Some(SURROUND), gl, gr, false)),
                Out::Hw(_) | Out::HwMono(_) => conns.push((crate::outstrips::dest_code(output), gl, gr, false)),
            }
            let n_out = conns.len();
            for (sk, snd) in sends.iter().enumerate() {
                let c = self.ext.send(node, n_tracks, sk, snd, vol, gl, gr).unwrap_or(crate::mixengine::Conn { gl: 0.0, gr: 0.0, dry: false });
                conns.push((Some(snd.bus), c.gl, c.gr, c.dry));
            }
            let mut peak = 0f32;
            for (k, (dest, cl, cr, dry)) in conns.into_iter().enumerate() {
                if self.plan.delay.get(node).and_then(|v| v.get(k)).copied().flatten().is_none() {
                    continue;
                }
                {
                    let (sl, sr) = self.ext.tap(dry, &l, &r);
                    for f in 0..frames {
                        el[f] = sl[f] * cl;
                        er[f] = sr[f] * cr;
                    }
                    // (sample-accurate volume / pan: the outputs and the post-fader sends)
                    if let Some((ml, mr)) = gain_ramp.as_ref().filter(|_| k < n_out || (crate::sampleacc::sends(sa_mode) && sends.get(k - n_out).is_some_and(|s| !s.pre))) {
                        for f in 0..frames {
                            el[f] *= ml[f];
                            er[f] *= mr[f];
                        }
                    }
                }
                if k < n_out {
                    let (ml, mr) = if self.pre_fader_meters { (&l, &r) } else { (&el, &er) };
                    for f in 0..frames {
                        peak = peak.max(ml[f].abs()).max(mr[f].abs());
                    }
                }
                if let Some(d) = self.edge_delays.get_mut(node).and_then(|v| v.get_mut(k)) {
                    d.process(&mut el, &mut er);
                }
                match dest {
                    Some(SURROUND) => {
                        let chans = if k < n_out { self.sur_chans.get_mut(node).and_then(|c| c.take()) } else { None };
                        if let Some(s) = self.surround.as_mut() {
                            match chans {
                                Some(c) => s.add_channels(&c, cl),
                                None => s.add(node, &el, &er),
                            }
                        }
                    }
                    None => {
                        for f in 0..frames {
                            out[2 * f] += el[f];
                            out[2 * f + 1] += er[f];
                        }
                    }
                    // (an output pair or a single output of the interface: outstrips.rs)
                    Some(d) if crate::outstrips::is_hw(d) => self.ext.outs.add(d, &el, &er, out, frames),
                    Some(b) => {
                        if let Some((bl, br)) = self.buses.get_mut(b) {
                            for f in 0..frames {
                                bl[f] += el[f];
                                br[f] += er[f];
                            }
                        }
                    }
                }
            }
            // (a record-enabled or monitored track's meter shows its input)
            if let Some(ip) = self.in_peak.get_mut(node).and_then(|p| p.take()).filter(|_| node < n_tracks) {
                peak = ip;
            }
            let m = if node < n_tracks { self.meters.get_mut(node) } else { self.aux_meters.get_mut(node - n_tracks) };
            if let Some(m) = m {
                *m = m.max(peak);
            }
            self.ext.meter(node, n_tracks, peak);
        }
        // (the buses as they are now: next block's bus side chains)
        if self.side_src.iter().any(|s| matches!(s, Some(SideSrc::Bus(_)))) || self.fx_side.values().any(|s| matches!(s, SideSrc::Bus(_))) {
            self.bus_prev.clone_from(&self.buses);
        }
        // the Stereo Out's own effects (Logic's master chain; deactivated in surround)
        if !self.master_units.inserts.is_empty() && self.surround.is_none() {
            for f in 0..frames {
                l[f] = out[2 * f];
                r[f] = out[2 * f + 1];
            }
            let (so, bp, inp) = (&self.side_out, &self.bus_prev, input.as_deref());
            feed_side(&mut self.master_units, FxStrip::Master, &self.fx_side, &|src| side_block(src, so, bp, inp, frames));
            let g = run_inserts(&mut self.master_units, &self.master_bypass, &mut l, &mut r, at);
            self.master_gr = self.master_gr.max(g);
            for f in 0..frames {
                out[2 * f] = l[f];
                out[2 * f + 1] = r[f];
            }
        }
        // surround: the surround master (and the Dolby Atmos renderer), folded for the device
        if let Some(s) = self.surround.as_mut() {
            // (the strips still on the Stereo Out: its fader, Balance and Mute first)
            self.ext.outs.stereo(out);
            s.finish(out, frames, at, self.master);
        }
        // the I/O utilities' sends, out of the hardware outputs they chose
        lg_fx::io_util::mix_send(out);
        if self.sf.is_none() {
            for v in &mut self.voices {
                for k in 0..frames {
                    v.env = if v.releasing { v.env * 0.9992 } else { (v.env + 0.01).min(1.0) };
                    let x = if v.drum {
                        // a short noisy click per drum note
                        let n = ((v.phase * 12.9898).sin() * 43758.547).fract() * 2.0 - 1.0;
                        v.env *= 0.9985;
                        n
                    } else {
                        // a soft saw
                        let s = 2.0 * v.phase - 1.0;
                        s * 0.6 + (v.phase * std::f32::consts::TAU).sin() * 0.4
                    };
                    v.phase = (v.phase + v.freq / crate::audio::rate() as f32).fract();
                    let y = x * v.amp * v.env;
                    out[2 * k] += y;
                    out[2 * k + 1] += y;
                }
            }
            self.voices.retain(|v| v.env > 0.0005 || !v.releasing);
        }
        // the metronome's click: Klopfgeist's sound (lg-synth utility)
        // (Tone = Klopfgeist's Tonality: a short click → a pitched, longer woodblock; Volume: the level)
        let click_len = lg_synth::utility::tone_length(self.click_cfg.tone, 0.5);
        if let Some((freq, ref mut t)) = self.click {
            let gain = 0.5 * lg_dsp::db_to_gain(self.click_cfg.volume_db) * crate::stextra::click_trim();
            for k in 0..frames {
                let y = lg_synth::utility::tone(*t, freq, self.click_cfg.tone, 0.5) * gain;
                out[2 * k] += y;
                out[2 * k + 1] += y;
                *t += 1.0 / crate::audio::rate() as f32;
            }
            if *t > click_len {
                self.click = None;
            }
        }
        if !self.clicks.is_empty() {
            let gain = 0.5 * lg_dsp::db_to_gain(self.click_cfg.volume_db) * crate::stextra::click_trim();
            let tone = self.click_cfg.tone;
            for (freq, t, amp) in &mut self.clicks {
                for k in 0..frames {
                    let y = lg_synth::utility::tone(*t, *freq, tone, 0.5) * gain * *amp;
                    out[2 * k] += y;
                    out[2 * k + 1] += y;
                    *t += 1.0 / crate::audio::rate() as f32;
                }
            }
            self.clicks.retain(|c| c.1 <= click_len);
        }
        let mut peak = 0f32;
        let mut over = 0f32;
        // (the Stereo Out's own fader, Balance and Mute: outstrips.rs)
        if self.surround.is_none() {
            self.ext.outs.stereo(out);
        }
        let mg = self.master * self.ext.master_gain();
        // (the other output strips: their faders, then the Master unless solo-safe)
        self.ext.outs.finish(mg, frames);
        for x in out.iter_mut() {
            over = over.max((*x * mg).abs());
            *x = (*x * mg).clamp(-1.0, 1.0);
            peak = peak.max(x.abs());
        }
        self.master_meter = self.master_meter.max(peak);
        self.ext.master_peak = self.ext.master_peak.max(over);
        let fall = 0.985f32.powf(frames as f32 / 64.0);
        for m in self.meters.iter_mut().chain(self.aux_meters.iter_mut()).chain(self.gr.iter_mut()).chain(self.aux_gr.iter_mut()) {
            *m *= fall;
        }
        self.master_gr *= fall;
        self.master_meter *= fall;
    }
}

impl Default for Engine {
    fn default() -> Self {
        Engine::new()
    }
}

/// Bounce (File > Bounce > Project or Section…): renders `tracks` offline from `from` to `to`
/// (ticks) plus a two-second tail, with the given SoundFont; stereo samples at crate::audio::rate().
pub fn bounce(tracks: Vec<PlayTrack>, tempo: f64, tempo_map: Vec<(u32, f64)>, soundfont: Option<&Path>, from: u32, to: u32) -> Vec<f32> {
    partrack::start_pool();
    lg_dsp::pool::flush_denormals();
    let mut e = Engine::new();
    e.tempo = tempo;
    e.tempo_map = tempo_map;
    e.tracks = tracks;
    e.load_soundfont(soundfont);
    e.pos = from as f64;
    e.playing = true;
    let mut out = Vec::new();
    let mut buf = vec![0f32; 2 * BLOCK];
    let tps = tempo / 60.0 * PPQ as f64 / crate::audio::rate() as f64;
    let tail = (2.0 * crate::audio::rate() as f64) as usize / BLOCK;
    while e.pos < to as f64 {
        e.render(&mut buf);
        out.extend_from_slice(&buf);
    }
    e.playing = false;
    e.all_off();
    let _ = tps;
    for _ in 0..tail {
        e.render(&mut buf);
        out.extend_from_slice(&buf);
    }
    out
}

/// Renders a prepared engine offline from `from` to `to` (ticks), then its tail: `tail_secs`
/// more at most, ending early once the sound has faded when `until_silent` (Bounce in Place,
/// freeze files, exporting tracks and regions). Interleaved stereo at crate::audio::rate().
pub fn render_offline(e: Engine, from: u32, to: u32, tail_secs: f32, until_silent: bool) -> Vec<f32> {
    render_offline_while(e, from, to, tail_secs, until_silent, &|| true)
}

/// `render_offline`, stopping early (what's made so far) as soon as `go` says false.
pub fn render_offline_while(mut e: Engine, from: u32, to: u32, tail_secs: f32, until_silent: bool, go: &dyn Fn() -> bool) -> Vec<f32> {
    partrack::start_pool();
    lg_dsp::pool::flush_denormals();
    // (offline renders run to `to`, past the Project End marker if asked)
    e.end = None;
    e.pos = from as f64;
    e.playing = true;
    let mut out = Vec::new();
    let mut buf = vec![0f32; 2 * BLOCK];
    while e.pos < to as f64 {
        if !go() {
            return out;
        }
        e.render(&mut buf);
        out.extend_from_slice(&buf);
    }
    e.playing = false;
    e.all_off();
    let blocks = (tail_secs.max(0.0) * crate::audio::rate() as f32) as usize / BLOCK;
    let mut quiet = 0;
    for _ in 0..blocks {
        if !go() {
            break;
        }
        e.render(&mut buf);
        out.extend_from_slice(&buf);
        quiet = if buf.iter().all(|x| x.abs() < 1e-4) { quiet + 1 } else { 0 };
        // (a quarter second of silence: the tail is over)
        if until_silent && quiet * BLOCK > crate::audio::rate() as usize / 4 {
            break;
        }
    }
    out
}

/// A 16-bit stereo WAV file of `samples` at crate::audio::rate().
pub fn wav_bytes(samples: &[f32]) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut b = Vec::with_capacity(44 + data_len as usize);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(36 + data_len).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&crate::audio::rate().to_le_bytes());
    b.extend_from_slice(&(crate::audio::rate() * 4).to_le_bytes());
    b.extend_from_slice(&4u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data_len.to_le_bytes());
    for x in samples {
        b.extend_from_slice(&((x.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    b
}

/// The system's General MIDI SoundFont (Linux distributions install one with FluidSynth / TiMidity).
pub fn system_soundfont() -> Option<PathBuf> {
    let candidates = ["/usr/share/sounds/sf2/default-GM.sf2", "/usr/share/sounds/sf2/FluidR3_GM.sf2", "/usr/share/soundfonts/default.sf2", "/usr/share/soundfonts/FluidR3_GM.sf2", "/usr/share/sounds/sf2/TimGM6mb.sf2", "/usr/share/sounds/sf3/default-GM.sf3"];
    candidates.iter().map(PathBuf::from).find(|p| p.exists())
}

/// rodio's side: pulls blocks from the engine.
struct Stream {
    engine: Arc<Mutex<Engine>>,
    buf: Vec<f32>,
    at: usize,
    /// The device's channel count and the channel being handed out in the frame at `at`
    /// (the Output Stereo pair routes the stereo mix onto two of them: mixplus.rs).
    chans: u16,
    ch: u16,
    /// This block's other output strips, by device channel (outstrips.rs).
    hw: Vec<(usize, Vec<f32>)>,
    /// LG_AUDIO_TRACE: the current device callback's start, blocks, and the last block's end.
    cb: Option<(std::time::Instant, u32, std::time::Instant)>,
    /// The device callback's thread id, for rtprio.rs to make it real-time (0 until known).
    rt: Arc<std::sync::atomic::AtomicI64>,
}

impl Stream {
    /// The thread pulling this block (the device's callback): told to rtprio.rs's helper once.
    #[inline]
    fn note_thread(&self) {
        use std::sync::atomic::Ordering::Relaxed;
        if self.rt.load(Relaxed) == 0 {
            self.rt.store(crate::rtprio::tid(), Relaxed);
        }
    }

    fn trace(&mut self, t0: std::time::Instant, t1: std::time::Instant, budget: f64, owed: u32, overload: bool) {
        let now = std::time::Instant::now();
        let budget_us = (budget * 1e6) as u64;
        crate::audiotrace::block(t1 - t0, now - t1, budget_us, owed, overload);
        // (a block starting well after the last one ended: a new device callback)
        match self.cb {
            Some((start, n, end)) if t0 - end < std::time::Duration::from_micros(300) => self.cb = Some((start, n + 1, now)),
            prev => {
                if let Some((start, n, end)) = prev {
                    crate::audiotrace::callback((end - start).as_micros() as u64, n as u64 * budget_us);
                }
                self.cb = Some((t0, 1, now));
            }
        }
    }
}

impl Iterator for Stream {
    type Item = f32;
    fn next(&mut self) -> Option<f32> {
        if self.chans > 2 {
            return self.next_routed();
        }
        if self.at >= self.buf.len() {
            self.note_thread();
            // (timed from before the lock: a wait for the app holding the engine is time lost too)
            let t0 = std::time::Instant::now();
            let mut e = self.engine.lock().unwrap_or_else(|e| e.into_inner());
            let t1 = std::time::Instant::now();
            lg_dsp::pool::flush_denormals();
            e.render(&mut self.buf);
            // (the Performance Meter's load and the overload check: settings8.rs)
            let budget = (self.buf.len() / 2) as f64 / crate::audio::rate() as f64;
            let playing = e.playing;
            crate::settings8::rendered(&mut e.ext, t0.elapsed().as_secs_f64(), budget, playing);
            if crate::audiotrace::on() {
                let (owed, overload) = (e.ext.over, e.ext.overload);
                drop(e);
                self.trace(t0, t1, budget, owed, overload);
            }
            self.at = 0;
        }
        let x = self.buf[self.at];
        self.at += 1;
        Some(x)
    }
}

impl Stream {
    /// One sample of a frame for a device with more than two channels: the stereo mix on the
    /// chosen Output Stereo pair (and on Output 1-2 too with Mirroring), silence elsewhere.
    fn next_routed(&mut self) -> Option<f32> {
        if self.at >= self.buf.len() {
            self.note_thread();
            let mut e = self.engine.lock().unwrap_or_else(|e| e.into_inner());
            lg_dsp::pool::flush_denormals();
            e.render(&mut self.buf);
            self.hw = std::mem::take(&mut e.ext.outs.block);
            self.at = 0;
        }
        let (l, r) = (self.buf[self.at], self.buf[self.at + 1]);
        let x = crate::mixplus::route_sample(self.ch, self.chans, l, r) + crate::outstrips::sample(&self.hw, self.ch, self.at / 2);
        self.ch += 1;
        if self.ch >= self.chans {
            self.ch = 0;
            self.at += 2;
        }
        Some(x)
    }
}

impl rodio::Source for Stream {
    fn current_span_len(&self) -> Option<usize> {
        None
    }
    fn channels(&self) -> rodio::ChannelCount {
        self.chans.max(2) as rodio::ChannelCount
    }
    fn sample_rate(&self) -> rodio::SampleRate {
        crate::audio::rate()
    }
    fn total_duration(&self) -> Option<std::time::Duration> {
        None
    }
}

/// Project Settings ▸ Metronome, as the engine plays it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickCfg {
    pub simple: bool,
    pub while_recording: bool,
    pub only_count_in: bool,
    pub bar: bool,
    pub beat: bool,
    pub division: bool,
    /// 0 (short click) … 1 (woodblock).
    pub tone: f32,
    pub volume_db: f32,
    /// Group clicks (compound meters' beat groups), polyphonic clicks (bar, group, beat and
    /// division notes together), and Klopfgeist's note and velocity for bar, group, beat,
    /// division.
    pub group: bool,
    pub poly: bool,
    pub notes: [u8; 4],
    pub vels: [u8; 4],
}

impl Default for ClickCfg {
    fn default() -> ClickCfg {
        ClickCfg { simple: true, while_recording: true, only_count_in: false, bar: true, beat: true, division: false, tone: 0.5, volume_db: 0.0, group: false, poly: false, notes: [93, 88, 88, 83], vels: [112, 100, 100, 88] }
    }
}

impl ClickCfg {
    /// Which of bar, group, beat, division click at a line that is a bar / group / beat line
    /// (Polyphonic clicks: all that apply; else the first that applies).
    pub fn levels(&self, bar: bool, group: bool, beat: bool) -> Vec<usize> {
        // (a bar line is also a group and a beat line; a group line is a beat line; divisions
        // click between beats)
        let applies = [bar, bar || group, bar || group || beat, !beat];
        let on = [self.bar, self.group, self.beat, self.division];
        let all: Vec<usize> = (0..4).filter(|&k| applies[k] && on[k]).collect();
        if self.poly { all } else { all.into_iter().take(1).collect() }
    }
}

/// The audio output: opened once; the engine plays through it for the app's life.
pub struct Output {
    pub engine: Arc<Mutex<Engine>>,
    _sink: Option<rodio::OutputStream>,
    pub error: Option<String>,
}

impl Output {
    /// An output device is open (not the silent stand-in of checks and failed opens).
    pub fn has_sink(&self) -> bool {
        self._sink.is_some()
    }

    pub fn open(engine: Arc<Mutex<Engine>>) -> Output {
        // (tests and snapshots: no sound device)
        if std::env::var_os("LG_SNAP").is_some() || std::env::var_os("LG_NOAUDIO").is_some() {
            return Output { engine, _sink: None, error: None };
        }
        Output::open_on(engine, None, None)
    }

    /// No output (Settings ▸ Audio ▸ Devices ▸ Enabled off, or while switching devices).
    pub fn silent(engine: Arc<Mutex<Engine>>) -> Output {
        Output { engine, _sink: None, error: None }
    }

    /// The output on a device by name (None: the system's default) with an I/O buffer size in
    /// frames (None: the device's own): Settings ▸ Audio ▸ Devices.
    pub fn open_on(engine: Arc<Mutex<Engine>>, device: Option<&str>, buffer: Option<u32>) -> Output {
        if std::env::var_os("LG_SNAP").is_some() || std::env::var_os("LG_NOAUDIO").is_some() {
            return Output { engine, _sink: None, error: None };
        }
        // (the audio workers, spawned here and never from the callback)
        partrack::start_pool();
        use rodio::cpal::traits::HostTrait;
        let host = host();
        let dev = device.and_then(|n| host.output_devices().ok()?.find(|d| rodio::cpal::traits::DeviceTrait::name(d).is_ok_and(|x| x == n)));
        // (ASIO has no system default: its first driver)
        let dev = dev.or_else(|| (driver_in_use() == "ASIO").then(|| host.default_output_device()).flatten());
        // (the I/O buffer Settings shows, 256 unless changed: the device's own default
        // can be 2048 frames or more under PipeWire, 40+ ms between a key and its sound)
        let n = buffer.unwrap_or(DEFAULT_IO_BUFFER);
        let rate = crate::audio::rate();
        let open = |fixed: bool| {
            let b = match dev.clone() {
                Some(d) => rodio::OutputStreamBuilder::from_device(d),
                None => rodio::OutputStreamBuilder::from_default_device(),
            }?;
            // (the device runs at the project's sample rate when it can)
            let b = b.with_sample_rate(rate);
            if fixed { b.with_buffer_size(rodio::cpal::BufferSize::Fixed(n)).open_stream() } else { b.open_stream() }
        };
        // (an ASIO driver may only take its own buffer sizes: then the one set in its panel;
        // anything else failing: the system's default output)
        let opened = open(true).or_else(|_| open(false)).or_else(|_| rodio::OutputStreamBuilder::open_default_stream());
        match opened {
            Ok(mut s) => {
                s.log_on_drop(false);
                let chans = s.config().channel_count();
                crate::mixplus::set_device_channels(chans);
                // (the callback's thread made real-time once it first pulls: rtprio.rs)
                let rt = Arc::new(std::sync::atomic::AtomicI64::new(0));
                crate::rtprio::watch_callback(rt.clone());
                s.mixer().add(Stream { engine: engine.clone(), buf: vec![0.0; BLOCK * 2], at: BLOCK * 2, chans, ch: 0, hw: Vec::new(), cb: None, rt });
                crate::audiotrace::start();
                Output { engine, _sink: Some(s), error: None }
            }
            Err(e) => Output { engine, _sink: None, error: Some(e.to_string()) },
        }
    }
}

impl Output {
    /// Plays a file once over whatever is playing (previews).
    pub fn preview(&self, path: &Path) {
        let Some(sink) = &self._sink else { return };
        let Some(samples) = load_audio(path) else { return };
        sink.mixer().add(rodio::buffer::SamplesBuffer::new(2, crate::audio::rate(), samples));
    }

    /// Plays a source over whatever is playing (the Browsers' previews, with their volume and
    /// stop); false without a sound device.
    pub fn add_source<S: rodio::Source + std::marker::Send + 'static>(&self, src: S) -> bool {
        let Some(sink) = &self._sink else { return false };
        sink.mixer().add(src);
        true
    }
}

/// A WAV / AIFF / MP3 / FLAC file as stereo samples at crate::audio::rate() (linear resampling).
pub fn load_audio(path: &Path) -> Option<Vec<f32>> {
    use rodio::Source;
    // (CAF: Apple Loops and other Core Audio files, aloops.rs)
    if let Some(v) = crate::aloops::load_caf(path) {
        return Some(v);
    }
    // (AIFF: recordings with File Type AIFF, Logic's default, and imported AIFF files)
    if path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "aif" | "aiff" | "aifc"))
        && let Ok(a) = lg_audio::AudioFile::read(path)
    {
        return Some(crate::aloops::to_engine(&a));
    }
    let f = std::fs::File::open(path).ok()?;
    let d = rodio::Decoder::try_from(f).ok()?;
    let ch = d.channels() as usize;
    let rate = d.sample_rate() as f64;
    let raw: Vec<f32> = d.collect();
    let frames = raw.len() / ch.max(1);
    let out_frames = (frames as f64 * crate::audio::rate() as f64 / rate) as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    for k in 0..out_frames {
        let src = k as f64 * rate / crate::audio::rate() as f64;
        let i = src as usize;
        let t = (src - i as f64) as f32;
        let get = |f: usize, c: usize| raw.get(f * ch + c.min(ch - 1)).copied().unwrap_or(0.0);
        for c in 0..2 {
            out.push(get(i, c) * (1.0 - t) + get(i + 1, c) * t);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_rates_are_the_engines() {
        assert_eq!(RATES, [44_100, 48_000, 88_200, 96_000, 176_400, 192_000]);
        // (unsupported rates and the current one change nothing)
        assert!(!set_rate(12_345));
        assert!(!set_rate(rate()));
        assert!(RATES.contains(&rate()));
    }

    /// A track playing one click (an audio region) at frame `at`.
    fn click_track(at: usize, inserts: &[&str]) -> PlayTrack {
        let mut a = vec![0f32; 2 * 4096];
        a[2 * at] = 0.5;
        a[2 * at + 1] = 0.5;
        PlayTrack { channel: 0, program: 0, notes: Vec::new(), audio: vec![(0, Arc::new(a))], volume: 1.0, pan: 0.0, mute: false, solo: false, eq: None, instrument: None, instrument_floats: Vec::new(), instrument_state: None, inserts: inserts.iter().map(|n| (n.to_string(), Vec::new())).collect(), sends: Vec::new(), auto_volume: Vec::new(), auto_pan: Vec::new() }
    }

    fn run(e: &mut Engine, blocks: usize) -> Vec<f32> {
        e.playing = true;
        e.program_changes();
        let mut out = Vec::new();
        let mut buf = vec![0f32; 2 * BLOCK];
        for _ in 0..blocks {
            e.render(&mut buf);
            out.extend_from_slice(&buf);
        }
        out
    }

    fn peaks(out: &[f32]) -> Vec<usize> {
        (0..out.len() / 2).filter(|&f| out[2 * f].abs() > 0.05).collect()
    }

    /// An instrument that notes the loudest side-chain sample it was handed.
    struct Probe(Arc<std::sync::atomic::AtomicU32>);
    impl lg_dsp::Plugin for Probe {
        fn params(&self) -> &[lg_dsp::Param] {
            &[]
        }
        fn get(&self, _: u32) -> f32 {
            0.0
        }
        fn set(&mut self, _: u32, _: f32) {}
        fn reset(&mut self) {}
    }
    impl lg_dsp::Instrument for Probe {
        fn note_on(&mut self, _: u8, _: u8) {}
        fn note_off(&mut self, _: u8) {}
        fn render(&mut self, _: &mut [f32], _: &mut [f32]) {}
        fn side_chain(&mut self, l: &[f32], r: &[f32]) {
            let m = l.iter().chain(r).fold(0f32, |a, x| a.max(x.abs()));
            let old = f32::from_bits(self.0.load(std::sync::atomic::Ordering::Relaxed));
            self.0.store(old.max(m).to_bits(), std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[test]
    fn side_chain_feeds_another_tracks_sound_to_the_instrument() {
        let seen = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let mut e = Engine::new();
        let mut quiet = click_track(100, &[]);
        quiet.audio.clear();
        e.tracks = vec![click_track(100, &[]), quiet];
        e.program_changes();
        e.units[1].instrument = Some(Box::new(Probe(seen.clone())));
        // no side chain: nothing arrives
        run(&mut e, 4);
        assert_eq!(f32::from_bits(seen.load(std::sync::atomic::Ordering::Relaxed)), 0.0);
        // Side Chain: track 1 — its click (after its effects, before the fader) arrives
        e.pos = 0.0;
        e.tracks[0].volume = 0.0;
        e.side_src = vec![None, Some(SideSrc::Track(0))];
        run(&mut e, 4);
        let m = f32::from_bits(seen.load(std::sync::atomic::Ordering::Relaxed));
        assert!((m - 0.5).abs() < 0.01, "the click reaches the side chain whatever the fader: {m}");
    }

    #[test]
    fn latency_compensation_lines_tracks_up() {
        // a Limiter's look-ahead on one track: with compensation both clicks land together
        let mut e = Engine::new();
        e.tracks = vec![click_track(200, &["Limiter"]), click_track(200, &[])];
        let out = run(&mut e, 40);
        let lat = e.latency();
        assert!(lat > 0, "the limiter reports its look-ahead");
        let pk = peaks(&out);
        assert!(!pk.is_empty());
        assert!(pk.iter().all(|f| f.abs_diff(200 + lat) <= 2), "one click at {}: {pk:?}", 200 + lat);
        // without, the plain track comes first
        let mut e = Engine::new();
        e.compensate = false;
        e.tracks = vec![click_track(200, &["Limiter"]), click_track(200, &[])];
        let pk = peaks(&run(&mut e, 40));
        assert!(pk.iter().any(|f| f.abs_diff(200) <= 1) && pk.iter().any(|f| *f > 200 + 4), "{pk:?}");
    }

    #[test]
    fn outputs_and_sends_reach_the_stereo_out_through_auxes() {
        // track → Bus 2 (output) → aux → Stereo Out; a pre-fader send to Bus 1 → aux
        let mut e = Engine::new();
        let mut t = click_track(100, &[]);
        t.volume = 0.0;
        t.sends = vec![Send { bus: 0, gain: 1.0, pre: true }];
        e.tracks = vec![t, click_track(300, &[])];
        e.track_out = vec![Out::Off, Out::Bus(1)];
        let aux = |bus| AuxBus { bus, volume: 1.0, pan: 0.0, mute: false, inserts: Vec::new(), bypass: Vec::new(), output: Out::Stereo, sends: Vec::new(), auto_volume: Vec::new() };
        e.auxes = vec![aux(0), aux(1)];
        let pk = peaks(&run(&mut e, 40));
        assert!(pk.contains(&100), "the pre-fader send is heard with the fader down: {pk:?}");
        assert!(pk.contains(&300), "the output to Bus 2 comes back through its aux: {pk:?}");
        // a muted aux silences what it carries
        e.auxes[1].mute = true;
        e.locate(0.0);
        let pk = peaks(&run(&mut e, 40));
        assert!(pk.contains(&100) && !pk.contains(&300), "{pk:?}");
    }

    #[test]
    fn feedback_is_cut_and_bypass_skips() {
        // an aux sending into its own bus doesn't run away
        let mut e = Engine::new();
        let mut t = click_track(100, &[]);
        t.sends = vec![Send { bus: 0, gain: 1.0, pre: false }];
        e.tracks = vec![t];
        e.track_out = vec![Out::Off];
        e.auxes = vec![AuxBus { bus: 0, volume: 1.0, pan: 0.0, mute: false, inserts: Vec::new(), bypass: Vec::new(), output: Out::Stereo, sends: vec![Send { bus: 0, gain: 1.0, pre: false }], auto_volume: Vec::new() }];
        let out = run(&mut e, 40);
        assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        assert_eq!(peaks(&out), vec![100]);
        // a bypassed Limiter adds no latency
        let mut e = Engine::new();
        e.tracks = vec![click_track(200, &["Limiter"]), click_track(200, &[])];
        e.track_bypass = vec![vec![true], vec![]];
        run(&mut e, 4);
        assert_eq!(e.latency(), 0);
    }

    #[test]
    fn bounces_the_demo_with_the_soundfont() {
        let Some(sf) = system_soundfont() else { return };
        let p = crate::demo::song();
        let tracks: Vec<PlayTrack> = p.tracks.iter().enumerate().map(|(i, t)| PlayTrack {
            channel: if t.kind == lg_core::TrackKind::Drummer { 9 } else { i as u8 },
            program: crate::app::program_for(&t.name, t.kind),
            notes: t.regions.iter().flat_map(|r| r.notes.iter().map(|n| (n.pos, n.pos + n.len, n.pitch, n.velocity))).collect(),
            audio: Vec::new(),
            volume: 1.0,
            pan: 0.0,
            mute: false,
            solo: false,
            eq: None,
            instrument: None,
            instrument_floats: Vec::new(), instrument_state: None,
            inserts: Vec::new(),
            sends: Vec::new(),
            auto_volume: Vec::new(),
            auto_pan: Vec::new(),
        }).collect();
        // two bars at 104 BPM: about 4.6 s, plus the tail
        let out = bounce(tracks, p.tempo, Vec::new(), Some(&sf), 0, 2 * 3840);
        let secs = out.len() as f64 / 2.0 / crate::audio::rate() as f64;
        assert!((secs - (2.0 * 4.0 * 60.0 / 104.0 + 2.0)).abs() < 0.1, "{secs} s");
        let rms = (out.iter().map(|x| x * x).sum::<f32>() / out.len() as f32).sqrt();
        assert!(rms > 0.01, "the bounce has sound: rms {rms}");
        let w = wav_bytes(&out[..2 * crate::audio::rate() as usize]);
        assert_eq!(&w[..4], b"RIFF");
        assert_eq!(w.len(), 44 + 2 * crate::audio::rate() as usize * 2);
    }

    #[test]
    fn each_track_mixes_on_its_own() {
        let Some(sf) = system_soundfont() else { return };
        let level = |vols: [f32; 2], mute: [bool; 2]| {
            let mut e = Engine::new();
            e.tracks = (0..2).map(|i| PlayTrack { channel: i as u8, program: 0, notes: vec![(0, 3840, 60 + 7 * i as u8, 100)], audio: Vec::new(), volume: vols[i], pan: 0.0, mute: mute[i], solo: false, eq: None, instrument: None, instrument_floats: Vec::new(), instrument_state: None, inserts: Vec::new(), sends: Vec::new(), auto_volume: Vec::new(), auto_pan: Vec::new() }).collect();
            e.load_soundfont(Some(&sf));
            e.playing = true;
            let mut buf = vec![0f32; 2 * BLOCK];
            let mut meters = [0f32; 2];
            for _ in 0..(crate::audio::rate() as usize / 4) / BLOCK {
                e.render(&mut buf);
                meters[0] = meters[0].max(e.meters[0]);
                meters[1] = meters[1].max(e.meters[1]);
            }
            meters
        };
        let both = level([1.0, 1.0], [false, false]);
        assert!(both[0] > 0.01 && both[1] > 0.01, "both tracks sound: {both:?}");
        let muted = level([1.0, 1.0], [true, false]);
        assert!(muted[0] < 1e-6 && muted[1] > 0.01, "muting one leaves the other: {muted:?}");
        let quieter = level([0.25, 1.0], [false, false]);
        assert!(quieter[0] < both[0] * 0.4, "−12 dB is quieter: {quieter:?} vs {both:?}");
    }

    #[test]
    fn plays_notes_in_time() {
        let mut e = Engine::new();
        e.tempo = 120.0;
        e.tracks = vec![PlayTrack { channel: 0, program: 0, notes: vec![(0, 480, 60, 100), (960, 1440, 64, 100)], audio: Vec::new(), volume: 1.0, pan: 0.0, mute: false, solo: false, eq: None, instrument: None, instrument_floats: Vec::new(), instrument_state: None, inserts: Vec::new(), sends: Vec::new(), auto_volume: Vec::new(), auto_pan: Vec::new() }];
        e.playing = true;
        let mut buf = vec![0f32; 2 * BLOCK];
        // half a second at 120 BPM = one beat = 960 ticks
        let blocks = (crate::audio::rate() as usize / 2) / BLOCK;
        let mut loud = 0f32;
        for _ in 0..blocks {
            e.render(&mut buf);
            loud = loud.max(buf.iter().fold(0f32, |a, x| a.max(x.abs())));
        }
        assert!((e.pos - 960.0).abs() < 10.0, "a beat played: {}", e.pos);
        assert!(loud > 0.01, "something sounded");
        // muted: silence
        e.locate(0.0);
        e.voices.clear();
        e.tracks[0].mute = true;
        let mut quiet = 0f32;
        for _ in 0..blocks {
            e.render(&mut buf);
            quiet = quiet.max(buf.iter().fold(0f32, |a, x| a.max(x.abs())));
        }
        assert!(quiet < 0.001, "muted track is silent ({quiet})");
    }
}
