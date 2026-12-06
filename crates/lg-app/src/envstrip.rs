//! Environment channel strip objects at work: the preview strip's volume, pan, effect and output
//! pair on auditioned audio (the highest audio strip after it is deleted), the master strip's
//! volume, Q-Reference and Flex Mode as remotes of the track, the MIDI Channel that controls a
//! strip, the Device pop-up for selected strips and the option buttons of Mixer-layer strips.
//! (Model: lg_core::envscore.)

use lg_audio::flex::Mode;
use lg_core::environment::{Id, Kind, Obj};
use lg_core::envscore as es;

use crate::app::App;

/// What the strip that plays auditioned audio does to it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewMix {
    pub gain: f32,
    /// -1 (left) to 1 (right).
    pub pan: f32,
    /// PREVIEW_FX index (0: none).
    pub fx: usize,
    /// The output pair (0: Output 1-2).
    pub pair: u16,
}

impl PreviewMix {
    pub const PLAIN: PreviewMix = PreviewMix { gain: 1.0, pan: 0.0, fx: 0, pair: 0 };
    pub fn is_plain(&self) -> bool {
        *self == PreviewMix::PLAIN
    }
}

/// The preview strip's settings; after it was deleted the highest-numbered audio strip's track
/// (volume, pan, mute); without strips, plain.
pub fn preview_mix(app: &App) -> PreviewMix {
    let env = &app.hub.env.env;
    match es::preview_target(env) {
        Some(o) if es::is_preview(o) => PreviewMix { gain: if o.on("mute") { 0.0 } else { es::logic_gain(o.p("vol")) }, pan: (o.p("pan") as f32 - 64.0) / 64.0, fx: o.p("pfx").max(0) as usize, pair: o.p("pout").max(0) as u16 },
        Some(o) => {
            let Some(t) = app.project.as_ref().and_then(|p| p.tracks.get(o.p("trk").max(0) as usize)) else { return PreviewMix::PLAIN };
            PreviewMix { gain: if t.mute { 0.0 } else { lg_dsp::db_to_gain(t.volume_db) }, pan: t.pan.clamp(-1.0, 1.0), fx: 0, pair: 0 }
        }
        None => PreviewMix::PLAIN,
    }
}

/// Stereo samples through the strip: fader, pan, effect, then onto the output pair of a device
/// with `chans` channels. Returns the samples and their channel count.
pub fn render(samples: Vec<f32>, mix: &PreviewMix, chans: u16) -> (Vec<f32>, u16) {
    let frames = samples.len() / 2;
    let (mut l, mut r): (Vec<f32>, Vec<f32>) = (samples.chunks_exact(2).map(|c| c[0]).collect(), samples.chunks_exact(2).map(|c| c[1]).collect());
    let rate = crate::audio::rate() as f32;
    match mix.fx {
        1 => lg_synth::dsp::Chorus::new(rate).process(&mut l, &mut r, 0.8, 0.6, 0.5),
        2 => lg_synth::dsp::Flanger::new(rate).process(&mut l, &mut r, 0.3, 0.7, 0.5),
        3 => lg_synth::dsp::Room::new(rate, 1.0).process(&mut l, &mut r, 0.3),
        _ => {}
    }
    let (gl, gr) = (mix.gain * (1.0 - mix.pan.max(0.0)), mix.gain * (1.0 + mix.pan.min(0.0)));
    let pair = if (mix.pair + 1) * 2 <= chans { mix.pair } else { 0 };
    let chans = if pair == 0 { 2 } else { chans.max(2) };
    let mut out = vec![0.0; frames * chans as usize];
    for i in 0..frames {
        out[i * chans as usize + pair as usize * 2] = l[i] * gl;
        out[i * chans as usize + pair as usize * 2 + 1] = r[i] * gr;
    }
    (out, chans)
}

/// The Mixer strip a synced aux or output strip object stands for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Link {
    Aux(usize),
    /// Output 1-2.
    StereoOut,
    /// Another output pair (1 = Output 3-4).
    Pair(u16),
}

pub fn link(o: &Obj) -> Option<Link> {
    if o.kind != Kind::ChannelStrip {
        return None;
    }
    match o.p("type") {
        es::AUX if o.p("aux") > 0 => Some(Link::Aux(o.p("aux") as usize - 1)),
        es::OUTPUT if o.p("outp") == 1 => Some(Link::StereoOut),
        es::OUTPUT if o.p("outp") > 1 => Some(Link::Pair(o.p("outp") as u16 - 1)),
        _ => None,
    }
}

/// A linked strip's fader (dB) and Mute as the Mixer has them.
pub fn link_state(app: &App, l: Link) -> Option<(f32, bool)> {
    match l {
        Link::Aux(i) => app.auxes.get(i).map(|a| (a.volume_db, a.mute)),
        Link::StereoOut => Some((app.mix.x.outs.stereo.volume_db, app.mix.x.outs.stereo.mute)),
        Link::Pair(p) => {
            let s = app.mix.x.outs.pair(p);
            Some((s.volume_db, s.mute))
        }
    }
}

pub fn set_link_db(app: &mut App, l: Link, db: f32) {
    let db = db.clamp(-90.0, 6.0);
    match l {
        Link::Aux(i) => {
            if let Some(a) = app.auxes.get_mut(i) {
                a.volume_db = db;
            }
            app.sync_mix();
        }
        Link::StereoOut => crate::outstrips::set_stereo_db(app, db),
        Link::Pair(p) => {
            let mut s = app.mix.x.outs.pair(p);
            s.volume_db = db;
            crate::outstrips::set_pair(app, p, s);
        }
    }
}

pub fn toggle_link_mute(app: &mut App, l: Link) {
    match l {
        Link::Aux(i) => {
            if let Some(a) = app.auxes.get_mut(i) {
                a.mute = !a.mute;
            }
            app.sync_mix();
        }
        Link::StereoOut => crate::outstrips::toggle_stereo_mute(app),
        Link::Pair(p) => {
            let mut s = app.mix.x.outs.pair(p);
            s.mute = !s.mute;
            crate::outstrips::set_pair(app, p, s);
        }
    }
}

/// Each frame: strip objects follow the tracks, aux strips and output strips.
pub fn frame(app: &mut App) {
    if !app.proj.on("Audio / Channel Strips / Automatic management of channel strip objects") {
        return;
    }
    let sig = (app.project.as_ref().map_or(0, |p| p.tracks.len()), app.auxes.len(), crate::outstrips::shown_pairs(app));
    if app.hub.envx.strip_sig.as_ref() != Some(&sig) {
        app.hub.envx.strip_sig = Some(sig);
        crate::envwin::sync_strips(app);
    }
}

/// The master strip's fader as Logic's 0-127 (the engine's master volume).
pub fn master_logic(app: &App) -> f32 {
    let g = app.engine.lock().map(|e| e.master).unwrap_or(1.0);
    crate::automation::db_to_logic(lg_dsp::gain_to_db(g))
}

/// The inputs Input strip objects feed into track strips (track, input), for input monitoring.
pub fn input_strip_monitors(app: &App) -> Vec<(usize, crate::recording::InputSel)> {
    app.hub.env.env.objects.iter().filter_map(es::input_strip_feed).filter_map(|(t, k)| Some((t, *crate::recording::InputSel::ALL.get(k)?))).collect()
}

/// The master strip moved: every audio output follows (external MIDI tracks never pass it).
pub fn set_master_logic(app: &mut App, v: f32) {
    let db = crate::automation::logic_to_db(v.clamp(0.0, 127.0));
    if let Ok(mut e) = app.engine.lock() {
        e.master = if db <= -89.0 { 0.0 } else { lg_dsp::db_to_gain(db) };
    }
}

/// The audio outputs a strip's Device pop-up lists ("System Default" first).
pub fn device_names() -> Vec<String> {
    let mut v = vec!["System Default".to_string()];
    if let Ok(d) = rodio::cpal::traits::HostTrait::output_devices(&crate::audio::host()) {
        v.extend(d.filter_map(|d| rodio::cpal::traits::DeviceTrait::name(&d).ok()));
    }
    v
}

/// The strip's device ("" System Default).
pub fn device_of(o: &Obj) -> &str {
    o.texts.get("device").map_or("", |s| s.as_str())
}

/// Reassigns channel strip objects to a hardware device.
pub fn set_device(app: &mut App, ids: &[Id], name: &str) {
    for id in ids {
        if let Some(o) = app.hub.env.env.obj_mut(*id).filter(|o| o.kind == Kind::ChannelStrip) {
            if name.is_empty() || name == "System Default" {
                o.texts.remove("device");
            } else {
                o.texts.insert("device".into(), name.to_string());
            }
        }
    }
}

/// Flex Mode pop-up index of a track (FLEX_MODES order).
pub fn flex_choice(app: &App, t: usize) -> i32 {
    let f = crate::flex::track(app, t);
    if !f.on {
        return 0;
    }
    match f.mode {
        Mode::Pitch | Mode::Monophonic => 1,
        Mode::Slicing => 2,
        Mode::Rhythmic => 3,
        Mode::Polyphonic => 4,
        Mode::Tempophone => 5,
        Mode::Speed => 6,
    }
}

/// A track strip object's Q-Reference and Flex Mode are the track's own (None: not a remote value).
pub fn remote(app: &App, o: &Obj, key: &str) -> Option<i32> {
    if o.kind != Kind::ChannelStrip || es::is_free_strip(o) || es::is_master(o) {
        return None;
    }
    let t = o.p("trk").max(0) as usize;
    let tr = app.project.as_ref()?.tracks.get(t)?;
    match key {
        "qref" => Some(tr.extra.set.q_reference as i32),
        "flex" => Some(flex_choice(app, t)),
        _ => None,
    }
}

/// The strip object's Q-Reference or Flex Mode was changed: the track takes it.
pub fn apply_remote(app: &mut App, o: &Obj, key: &str, v: i32) {
    let t = o.p("trk").max(0) as usize;
    match key {
        "qref" => {
            if let Some(s) = crate::tm::set_mut(app, t) {
                s.q_reference = v != 0;
            }
        }
        "flex" => match v {
            0 => {
                let was = crate::flex::track(app, t);
                app.flex.tracks.insert(t, crate::flex::TrackFlex { on: false, ..was });
            }
            n => {
                let mode = [Mode::Monophonic, Mode::Monophonic, Mode::Slicing, Mode::Rhythmic, Mode::Polyphonic, Mode::Tempophone, Mode::Speed, Mode::Polyphonic][n.clamp(0, 7) as usize];
                crate::flex::set_mode(app, t, mode);
            }
        },
        _ => {}
    }
    app.after_edit();
}

/// A strip with MIDI Channel set takes Control 7 (volume) and 10 (pan) on that channel as its
/// track's volume and pan (true: taken).
pub fn strip_cc(app: &mut App, t: usize, ch: u8, cc: u8, val: u8) -> bool {
    if !matches!(cc, 7 | 10) {
        return false;
    }
    let hit = app.hub.env.env.objects.iter().any(|o| o.kind == Kind::ChannelStrip && !es::is_free_strip(o) && o.p("trk") == t as i32 && o.p("midich") == ch as i32 + 1);
    if !hit {
        return false;
    }
    if let Some(tr) = app.project.as_mut().and_then(|p| p.tracks.get_mut(t)) {
        if cc == 7 {
            tr.volume_db = crate::automation::logic_to_db(val as f32);
        } else {
            tr.pan = (val as f32 - 64.0) / 64.0;
        }
    }
    app.sync_mix();
    true
}

/// A click on an option button of a Mixer-layer strip object: the track is selected and the
/// option opens (EQ: the Channel EQ; the others: the Mixer with the strip selected).
pub fn press_button(app: &mut App, o: &Obj, label: &str) {
    if es::is_master(o) || o.kind != Kind::ChannelStrip {
        return;
    }
    let t = o.p("trk").max(0) as usize;
    if es::is_free_strip(o) || app.project.as_ref().is_none_or(|p| t >= p.tracks.len()) {
        return;
    }
    app.selected_track = Some(t);
    if label == "EQ" {
        app.eq_window = Some(t);
    } else {
        app.bottom = crate::app::Bottom::Mixer;
        app.mix.selected.clear();
        app.mix.selected.insert(t);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(app: &mut App, ty: i32, trk: i32) -> Id {
        let layer = app.hub.env.env.layers.iter().position(|l| l == "Mixer").unwrap_or(0);
        let id = app.hub.env.env.add(Kind::ChannelStrip, layer, 0.0, 0.0);
        let o = app.hub.env.env.obj_mut(id).unwrap();
        o.set("type", ty);
        o.set("trk", trk);
        id
    }

    #[test]
    fn preview_strip_gain_pan_effect_and_output_pair() {
        let src: Vec<f32> = (0..2000).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
        let (o, c) = render(src.clone(), &PreviewMix::PLAIN, 2);
        assert_eq!((c, o.len(), o[0]), (2, 2000, 0.5));
        let (o, _) = render(src.clone(), &PreviewMix { gain: 0.5, pan: 1.0, fx: 0, pair: 0 }, 2);
        assert_eq!((o[0], o[1]), (0.0, -0.25), "full right: the left side is silent");
        // output 3-4 on a four channel device: the other pair stays silent
        let (o, c) = render(src.clone(), &PreviewMix { pair: 1, ..PreviewMix::PLAIN }, 4);
        assert_eq!((c, o[0], o[1], o[2], o[3]), (4, 0.0, 0.0, 0.5, -0.5));
        // a pair the device doesn't have falls back to Output 1-2
        assert_eq!(render(src.clone(), &PreviewMix { pair: 3, ..PreviewMix::PLAIN }, 2).1, 2);
        // an effect changes the sound
        let (fx, _) = render(src.clone(), &PreviewMix { fx: 2, ..PreviewMix::PLAIN }, 2);
        assert_ne!(fx, src);
    }

    #[test]
    fn the_highest_audio_strip_plays_when_the_preview_strip_is_gone() {
        let mut app = crate::tm::test_app();
        let pv = strip(&mut app, es::PREVIEW, 0);
        app.hub.env.env.obj_mut(pv).unwrap().set("vol", 0);
        assert_eq!(preview_mix(&app).gain, 0.0);
        app.hub.env.env.delete(&[pv]);
        let a = strip(&mut app, 0, 0);
        let _ = a;
        app.project.as_mut().unwrap().tracks[0].volume_db = -6.0;
        let g = preview_mix(&app).gain;
        assert!((g - lg_dsp::db_to_gain(-6.0)).abs() < 1e-4);
        app.project.as_mut().unwrap().tracks[0].mute = true;
        assert_eq!(preview_mix(&app).gain, 0.0);
    }

    #[test]
    fn master_strip_moves_the_engine_master() {
        let mut app = crate::tm::test_app();
        set_master_logic(&mut app, 90.0);
        assert!((master_logic(&app) - 90.0).abs() < 0.5);
        set_master_logic(&mut app, 0.0);
        assert_eq!(app.engine.lock().unwrap().master, 0.0);
    }

    #[test]
    fn q_reference_flex_and_midi_channel_are_the_tracks() {
        let mut app = crate::tm::test_app();
        let id = strip(&mut app, 0, 0);
        let o = app.hub.env.env.obj(id).unwrap().clone();
        assert_eq!(remote(&app, &o, "qref"), Some(0));
        apply_remote(&mut app, &o, "qref", 1);
        assert_eq!(remote(&app, &o, "qref"), Some(1));
        apply_remote(&mut app, &o, "flex", 2);
        assert_eq!(remote(&app, &o, "flex"), Some(2));
        apply_remote(&mut app, &o, "flex", 0);
        assert_eq!(remote(&app, &o, "flex"), Some(0));
        // MIDI Channel 3: Control 7 on channel 3 sets the track's volume
        assert!(!strip_cc(&mut app, 0, 2, 7, 90));
        app.hub.env.env.obj_mut(id).unwrap().set("midich", 3);
        assert!(strip_cc(&mut app, 0, 2, 7, 90));
        assert!(app.project.as_ref().unwrap().tracks[0].volume_db.abs() < 0.01);
        assert!(!strip_cc(&mut app, 0, 1, 7, 10));
    }

    #[test]
    fn aux_and_output_strips_get_objects_that_are_the_mixer_strips() {
        let mut app = crate::tm::test_app();
        app.auxes.push(crate::app::AuxStrip { name: "Aux 9".into(), bus: 0, volume_db: -3.0, pan: 0.0, mute: false, solo: false, inserts: Vec::new(), output: Default::default() });
        crate::envwin::sync_strips(&mut app);
        let objs = &app.hub.env.env.objects;
        let aux = objs.iter().find(|o| o.kind == Kind::ChannelStrip && link(o) == Some(Link::Aux(app.auxes.len() - 1))).expect("an aux strip object").clone();
        assert!(objs.iter().any(|o| link(o) == Some(Link::StereoOut)), "Output 1-2");
        assert_eq!(aux.name, "Aux 9");
        let l = link(&aux).unwrap();
        assert_eq!(link_state(&app, l), Some((-3.0, false)));
        set_link_db(&mut app, l, -12.0);
        toggle_link_mute(&mut app, l);
        assert_eq!(link_state(&app, l), Some((-12.0, true)));
        // synced again: no duplicates
        let n = app.hub.env.env.objects.len();
        crate::envwin::sync_strips(&mut app);
        assert_eq!(app.hub.env.env.objects.len(), n);
        let so = Link::StereoOut;
        toggle_link_mute(&mut app, so);
        assert_eq!(link_state(&app, so).map(|x| x.1), Some(true));
    }

    #[test]
    fn input_strips_make_their_track_hear_the_input() {
        let mut app = crate::tm::test_app();
        assert!(input_strip_monitors(&app).is_empty());
        let id = strip(&mut app, es::INPUT, 1);
        app.hub.env.env.obj_mut(id).unwrap().set("inp", 2);
        assert_eq!(input_strip_monitors(&app), vec![(1, crate::recording::InputSel::Input2)]);
    }

    #[test]
    fn device_reassigns_the_selected_strips() {
        let mut app = crate::tm::test_app();
        let (a, b) = (strip(&mut app, 0, 0), strip(&mut app, 0, 1));
        set_device(&mut app, &[a, b], "USB Interface");
        assert_eq!(device_of(app.hub.env.env.obj(b).unwrap()), "USB Interface");
        set_device(&mut app, &[a], "System Default");
        assert_eq!(device_of(app.hub.env.env.obj(a).unwrap()), "");
    }

    #[test]
    fn option_buttons_open_the_strips_options() {
        let mut app = crate::tm::test_app();
        let id = strip(&mut app, 0, 1);
        let o = app.hub.env.env.obj(id).unwrap().clone();
        press_button(&mut app, &o, "EQ");
        assert_eq!((app.selected_track, app.eq_window), (Some(1), Some(1)));
        press_button(&mut app, &o, "Sends");
        assert_eq!(app.bottom, crate::app::Bottom::Mixer);
        assert!(app.mix.selected.contains(&1));
    }
}
