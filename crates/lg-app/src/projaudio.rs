//! The Project Audio Browser (Project Files ▸ Project in the right pane; Window ▸ Open Project
//! Audio, ⌘8, as a window), as Logic's: the project's audio files, each with the regions made
//! from it (disclosure arrow), the Icon column (missing file, follows the project tempo, has
//! tempo information), the Info column (sample rate, bit depth, format, size; a bar for the
//! file's length with its regions' parts coloured, or a waveform overview), the Bpm column,
//! Play / Cycle / volume, its local menus (Edit, View, Audio File) and its key commands. Files
//! and regions can be added, renamed, deleted, sorted and grouped; files backed up, copied or
//! converted, moved out of the project, optimized; region information exported and imported.

#[allow(unused_imports)]
use crate::menuscroll::{PopupFit as _, ResponseFit as _, UiFit as _};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use egui::{pos2, vec2, Align2, Color32, Rect, Sense, Stroke};
use lg_core::TrackKind;

use crate::app::App;
use crate::look;

/// The key commands and menu items this file runs (Project Audio group, its local menus).
pub const COMMANDS: &[&str] = &[
    "Select Previous Audio File", "Select Next Audio File", "Show Audio File Details", "Hide Audio File Details", "Rename…", "Add Audio File…", "Add Region", "Delete Files", "Optimize Files…", "Backup Files", "Copy/Convert Files…", "Move Files out of Project", "Select Used", "Select Unused", "Show All Regions", "Hide All Regions", "Import Region Information", "Export Region Information", "Save Region(s) As…", "Create Group…", "Delete Selected Audio File Groups",
    "Open Project Audio", "Open Project Audio…", "Show/Hide Project Audio", "Show/Hide All Files Browser",
];

/// Sorting (View ▸ Sort Files By).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    None,
    Name,
    Size,
    Length,
    Drive,
    BitDepth,
    FileType,
}

/// Grouping (View ▸ Group Files By).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Group {
    #[default]
    None,
    Location,
    Attributes,
    Selection,
}

/// A region kept in the project's audio pool, not placed on a track (Add Region, Import Region
/// Information).
#[derive(Clone, Debug, PartialEq)]
pub struct PoolRegion {
    pub file: PathBuf,
    pub name: String,
    /// Start and length in the file (seconds).
    pub start: f64,
    pub len: f64,
}

#[derive(Default)]
pub struct State {
    /// Files added (Add Audio File…) beyond those the regions use.
    pub added: Vec<PathBuf>,
    pub pool: Vec<PoolRegion>,
    /// Files shown with their regions.
    pub open: BTreeSet<PathBuf>,
    pub selected: BTreeSet<PathBuf>,
    /// A region selected: placed (track, region) or pool index.
    pub sel_region: Option<RegionRef>,
    pub details: bool,
    pub sort: Sort,
    pub group: Group,
    /// Selection groups (Create Group…): name, files.
    pub groups: Vec<(String, BTreeSet<PathBuf>)>,
    pub volume: f32,
    pub cycle: bool,
    pub window: bool,
    pub rename: Option<(RenameWhat, String)>,
    pub group_name: Option<String>,
    pub confirm_delete: bool,
    /// Delete Files ▸ Move to Trash: the files go to the Trash when the project closes (as
    /// Logic's; until then Undo brings their regions back and nothing is lost).
    pub trash_on_close: Vec<PathBuf>,
    pub convert: Option<Convert>,
    /// ⌘C on a file (⌘V makes a region of it).
    pub copied: Option<PathBuf>,
    /// The Optimize sheet: its Additional Preservation (ms).
    pub optimize_ms: Option<f32>,
    /// The pane's rect (keys go to it under the pointer).
    pub rect: Option<Rect>,
    info_cache: HashMap<PathBuf, Option<FileInfo>>,
    overviews: HashMap<PathBuf, Option<Vec<(f32, f32)>>>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RegionRef {
    Placed(usize, usize),
    Pool(usize),
}

#[derive(Clone, Debug, PartialEq)]
pub enum RenameWhat {
    File(PathBuf),
    Region(RegionRef),
}

/// The Copy/Convert sheet's choices.
#[derive(Clone, Debug, PartialEq)]
pub struct Convert {
    pub rate: u32,
    pub bits: u16,
    pub move_refs: bool,
    /// One file copied: its new name (several keep theirs).
    pub name: String,
    pub format: crate::share::FileType,
    pub dither: crate::share::Dither,
    pub stereo: StereoConv,
    /// The folder the copies go to (New Folder makes one inside it).
    pub dest: PathBuf,
}

/// The Copy/Convert sheet's Stereo Conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StereoConv {
    Keep,
    /// Both channels mixed into one mono file.
    Mono,
    /// Two mono files, ".L" and ".R".
    Split,
}

impl StereoConv {
    pub const ALL: [(StereoConv, &'static str); 3] = [(StereoConv::Keep, "No Conversion"), (StereoConv::Mono, "Stereo to Mono"), (StereoConv::Split, "Split Stereo (two mono files)")];
}

/// The files a file's channels make under `conv`: (name suffix, channels).
pub fn stereo_convert(chans: &[Vec<f32>], conv: StereoConv) -> Vec<(&'static str, Vec<Vec<f32>>)> {
    if chans.len() != 2 || conv == StereoConv::Keep {
        return vec![("", chans.to_vec())];
    }
    match conv {
        StereoConv::Mono => vec![("", vec![crate::share::mono_mix(&chans[0], &chans[1])])],
        _ => vec![(".L", vec![chans[0].clone()]), (".R", vec![chans[1].clone()])],
    }
}

/// Compressed audio (not PCM): its regions and rows get the compressed-file symbol.
pub fn is_compressed(p: &Path) -> bool {
    let e = p.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    ["mp3", "m4a", "aac", "ogg", "oga", "opus", "flac", "wma"].contains(&e.as_str())
}

/// What a file's header says.
#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub rate: u32,
    pub bits: u16,
    pub channels: u16,
    pub bytes: u64,
    pub seconds: f64,
    pub format: String,
}

impl FileInfo {
    pub fn text(&self) -> String {
        let ch = match self.channels {
            1 => "Mono".to_string(),
            2 => "Stereo".to_string(),
            n => match crate::surrind::format_of_channels(n as usize, lg_dsp::surround::Format::S51) {
                Some(f) if n == 6 || n == 4 => format!("{}", crate::surrind::label(f)),
                _ => format!("{n} ch"),
            },
        };
        let bits = if self.bits > 0 { format!("{} Bit", self.bits) } else { "—".into() };
        format!("{} Hz  {bits}  {ch}  {}  {}", self.rate, self.format, size_text(self.bytes))
    }
}

pub fn size_text(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
    } else if b >= 1 << 20 {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    } else {
        format!("{:.0} KB", (b as f64 / 1024.0).max(1.0))
    }
}

/// Reads a WAV / AIFF header (other formats: the decoder's rate and channels).
pub fn file_info(p: &Path) -> Option<FileInfo> {
    let bytes = std::fs::metadata(p).ok()?.len();
    let ext = p.extension().map(|e| e.to_string_lossy().to_uppercase()).unwrap_or_default();
    let mut head = vec![0u8; 4096];
    let n = {
        use std::io::Read;
        let mut f = std::fs::File::open(p).ok()?;
        f.read(&mut head).ok()?
    };
    head.truncate(n);
    if head.len() >= 12 && &head[0..4] == b"RIFF" && &head[8..12] == b"WAVE" {
        let mut i = 12;
        let (mut rate, mut bits, mut ch, mut data) = (0u32, 0u16, 0u16, 0u64);
        while i + 8 <= head.len() {
            let id = &head[i..i + 4];
            let len = u32::from_le_bytes(head[i + 4..i + 8].try_into().ok()?) as usize;
            if id == b"fmt " && i + 24 <= head.len() {
                ch = u16::from_le_bytes(head[i + 10..i + 12].try_into().ok()?);
                rate = u32::from_le_bytes(head[i + 12..i + 16].try_into().ok()?);
                bits = u16::from_le_bytes(head[i + 22..i + 24].try_into().ok()?);
            }
            if id == b"data" {
                data = len as u64;
                break;
            }
            i += 8 + len + (len & 1);
        }
        let frame = (bits as u64 / 8).max(1) * ch.max(1) as u64;
        let seconds = if rate > 0 { data.min(bytes) as f64 / frame as f64 / rate as f64 } else { 0.0 };
        return Some(FileInfo { rate, bits, channels: ch, bytes, seconds, format: "WAVE".into() });
    }
    if head.len() >= 12 && &head[0..4] == b"FORM" && (&head[8..12] == b"AIFF" || &head[8..12] == b"AIFC") {
        let mut i = 12;
        while i + 8 <= head.len() {
            let id = &head[i..i + 4];
            let len = u32::from_be_bytes(head[i + 4..i + 8].try_into().ok()?) as usize;
            if id == b"COMM" && i + 26 <= head.len() {
                let ch = u16::from_be_bytes(head[i + 8..i + 10].try_into().ok()?);
                let frames = u32::from_be_bytes(head[i + 10..i + 14].try_into().ok()?);
                let bits = u16::from_be_bytes(head[i + 14..i + 16].try_into().ok()?);
                let rate = extended_to_f64(&head[i + 16..i + 26]) as u32;
                let seconds = if rate > 0 { frames as f64 / rate as f64 } else { 0.0 };
                return Some(FileInfo { rate, bits, channels: ch, bytes, seconds, format: "AIFF".into() });
            }
            i += 8 + len + (len & 1);
        }
    }
    if head.len() >= 8 && &head[0..4] == b"caff" {
        let c = lg_audio::caf::Caf::parse(&std::fs::read(p).ok()?).ok()?;
        let bits = if c.desc.bits > 0 { c.desc.bits as u16 } else { 16 };
        return Some(FileInfo { rate: c.desc.rate.round() as u32, bits, channels: c.desc.channels as u16, bytes, seconds: c.seconds(), format: "CAF".into() });
    }
    use rodio::Source;
    let d = rodio::Decoder::try_from(std::fs::File::open(p).ok()?).ok()?;
    let seconds = d.total_duration().map(|t| t.as_secs_f64()).unwrap_or(0.0);
    Some(FileInfo { rate: d.sample_rate(), bits: 0, channels: d.channels(), bytes, seconds, format: ext })
}

/// AIFF's 80-bit sample rate.
fn extended_to_f64(b: &[u8]) -> f64 {
    let exp = (((b[0] as i32) & 0x7f) << 8 | b[1] as i32) - 16383;
    let mant = u64::from_be_bytes(b[2..10].try_into().unwrap_or([0; 8]));
    mant as f64 * 2f64.powi(exp - 63)
}

/// A file's tempo from its name (loops), else none.
pub fn file_bpm(p: &Path) -> Option<f64> {
    crate::soundlib::bpm_in_name(&p.file_stem()?.to_string_lossy())
}

/// A file's original tempo, as the Bpm column shows: its Smart Tempo analysis (the file tempo,
/// as edited in the Smart Tempo Editor) when it has one, else the tempo in its name.
pub fn original_bpm(app: &App, p: &Path) -> Option<f64> {
    app.audio_edit.st.maps.get(p).map(|a| a.map.tempo()).or_else(|| file_bpm(p))
}

/// The project's audio files in order (first use), with the regions placed from each.
pub fn files(app: &App) -> Vec<(PathBuf, Vec<RegionRef>)> {
    let mut out: Vec<(PathBuf, Vec<RegionRef>)> = Vec::new();
    let add = |f: &Path, r: Option<RegionRef>, out: &mut Vec<(PathBuf, Vec<RegionRef>)>| {
        let i = match out.iter().position(|x| x.0 == f) {
            Some(i) => i,
            None => {
                out.push((f.to_path_buf(), Vec::new()));
                out.len() - 1
            }
        };
        if let Some(r) = r {
            out[i].1.push(r);
        }
    };
    if let Some(p) = &app.project {
        for (t, tr) in p.tracks.iter().enumerate() {
            for (r, rg) in tr.regions.iter().enumerate() {
                if let Some(a) = &rg.audio {
                    add(&a.file, Some(RegionRef::Placed(t, r)), &mut out);
                }
            }
        }
    }
    for (k, pr) in app.pa.pool.iter().enumerate() {
        add(&pr.file, Some(RegionRef::Pool(k)), &mut out);
    }
    for f in &app.pa.added {
        add(f, None, &mut out);
    }
    out
}

/// Files used by regions on tracks.
fn used(app: &App) -> BTreeSet<PathBuf> {
    files(app).into_iter().filter(|(_, r)| r.iter().any(|x| matches!(x, RegionRef::Placed(..)))).map(|x| x.0).collect()
}

/// A file's waveform overview (200 min / max pairs), made once.
fn overview(app: &mut App, p: &Path) -> Option<Vec<(f32, f32)>> {
    app.pa.overviews.entry(p.to_path_buf()).or_insert_with(|| {
        let s = crate::audio::load_audio(p)?;
        let frames = s.len() / 2;
        let n = 200usize;
        let per = (frames / n).max(1);
        Some((0..n.min(frames)).map(|k| {
            let seg = &s[k * per * 2..((k + 1) * per * 2).min(s.len())];
            let lo = seg.iter().copied().fold(0.0f32, f32::min);
            let hi = seg.iter().copied().fold(0.0f32, f32::max);
            (lo.max(-1.0), hi.min(1.0))
        }).collect())
    }).clone()
}

fn info(app: &mut App, p: &Path) -> Option<FileInfo> {
    app.pa.info_cache.entry(p.to_path_buf()).or_insert_with(|| file_info(p)).clone()
}

/// The files in the order shown (sorted, then grouped): (group heading, files).
fn arranged(app: &mut App) -> Vec<(String, Vec<(PathBuf, Vec<RegionRef>)>)> {
    let mut fs = files(app);
    match app.pa.sort {
        Sort::None => {}
        Sort::Name => fs.sort_by_key(|f| f.0.file_name().map(|n| n.to_string_lossy().to_lowercase())),
        Sort::Size => {
            let sizes: Vec<u64> = fs.iter().map(|f| std::fs::metadata(&f.0).map(|m| m.len()).unwrap_or(0)).collect();
            let mut idx: Vec<usize> = (0..fs.len()).collect();
            idx.sort_by_key(|&i| std::cmp::Reverse(sizes[i]));
            fs = idx.into_iter().map(|i| fs[i].clone()).collect();
        }
        // Drive: by the volume the file is on (its mount's top folders), then name
        Sort::Drive => fs.sort_by_key(|f| (f.0.components().take(3).map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/"), f.0.file_name().map(|n| n.to_string_lossy().to_lowercase()))),
        // Bit Depth: decreasing
        Sort::BitDepth => {
            let bits: Vec<u16> = fs.iter().map(|f| info(app, &f.0).map_or(0, |i| i.bits)).collect();
            let mut idx: Vec<usize> = (0..fs.len()).collect();
            idx.sort_by_key(|&i| std::cmp::Reverse(bits[i]));
            fs = idx.into_iter().map(|i| fs[i].clone()).collect();
        }
        Sort::FileType => fs.sort_by_key(|f| (f.0.extension().map(|e| e.to_string_lossy().to_lowercase()), f.0.file_name().map(|n| n.to_string_lossy().to_lowercase()))),
        Sort::Length => {
            let lens: Vec<f64> = fs.iter().map(|f| info(app, &f.0).map_or(0.0, |i| i.seconds)).collect();
            let mut idx: Vec<usize> = (0..fs.len()).collect();
            idx.sort_by(|&a, &b| lens[b].partial_cmp(&lens[a]).unwrap_or(std::cmp::Ordering::Equal));
            fs = idx.into_iter().map(|i| fs[i].clone()).collect();
        }
    }
    let key = |app: &mut App, f: &Path| -> String {
        match app.pa.group {
            Group::None => String::new(),
            // (named after the parent folder)
            Group::Location => f.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().to_string()).unwrap_or_default(),
            Group::Attributes => info(app, f).map(|i| attributes_name(i.bits, i.channels, &i.format)).unwrap_or_else(|| "Missing".into()),
            Group::Selection => app.pa.groups.iter().find(|g| g.1.contains(f)).map(|g| g.0.clone()).unwrap_or_else(|| "Not in a group".into()),
        }
    };
    let mut out: Vec<(String, Vec<(PathBuf, Vec<RegionRef>)>)> = Vec::new();
    for f in fs {
        let k = key(app, &f.0);
        match out.iter_mut().find(|g| g.0 == k) {
            Some(g) => g.1.push(f),
            None => out.push((k, vec![f])),
        }
    }
    // Location groups alphabetically; files of deleted groups at the top
    if app.pa.group == Group::Location {
        out.sort_by_key(|g| g.0.to_lowercase());
    }
    if let Some(i) = out.iter().position(|g| g.0 == "Not in a group") {
        let g = out.remove(i);
        out.insert(0, g);
    }
    out
}

/// A File Attributes group's name, as Logic's: "16 bit Mono AIFF".
pub fn attributes_name(bits: u16, channels: u16, format: &str) -> String {
    let f = match format.to_uppercase().as_str() {
        "WAV" | "WAVE" => "WAVE".to_string(),
        "AIF" | "AIFF" => "AIFF".to_string(),
        o => o.to_string(),
    };
    format!("{bits} bit {} {f}", if channels == 1 { "Mono" } else { "Stereo" })
}

/// Add Region's name: the file's name, then .1, .2 … after the regions it already has.
pub fn next_region_name(stem: &str, existing: usize) -> String {
    if existing == 0 { stem.to_string() } else { format!("{stem}.{existing}") }
}

/// A region's name, its start and length in the file (seconds).
pub(crate) fn region_span(app: &App, r: RegionRef) -> Option<(String, f64, f64)> {
    match r {
        RegionRef::Placed(t, k) => {
            let rg = app.project.as_ref()?.tracks.get(t)?.regions.get(k)?;
            let a = rg.audio.as_ref()?;
            let len = app.seconds_at((rg.start + rg.length) as f64) - app.seconds_at(rg.start as f64);
            let rate = info_rate(a.file.as_path()).unwrap_or(crate::audio::rate()) as f64;
            let off = app.audio_edit.regions.get(&(t, k)).map_or(0.0, |x| x.offset as f64 / rate);
            Some((rg.name.clone(), off, len.min(a.seconds.max(len))))
        }
        RegionRef::Pool(i) => app.pa.pool.get(i).map(|p| (p.name.clone(), p.start, p.len)),
    }
}

fn info_rate(p: &Path) -> Option<u32> {
    file_info(p).map(|i| i.rate)
}

fn missing(p: &Path) -> bool {
    !p.exists()
}

/// The key_command hook: the Project Audio commands no other area has (the rest run while the
/// pointer is over the browser, `key_press`).
pub fn global(app: &mut App, name: &str) -> bool {
    if matches!(name, "Select Previous Audio File" | "Select Next Audio File" | "Add Region" | "Rename…") || !COMMANDS.contains(&name) {
        return false;
    }
    command(app, name)
}

/// Runs a Project Audio command. True when it's this file's.
pub fn command(app: &mut App, name: &str) -> bool {
    match name {
        "Open Project Audio" | "Open Project Audio…" => app.pa.window = true,
        "Show/Hide All Files Browser" => {
            app.right_pane = if app.right_pane == Some(crate::app::RightPane::Files) && app.pf_tab == 1 { None } else { Some(crate::app::RightPane::Files) };
            app.pf_tab = 1;
        }
        "Show/Hide Project Audio" => {
            app.right_pane = if app.right_pane == Some(crate::app::RightPane::Files) && app.pf_tab == 0 { None } else { Some(crate::app::RightPane::Files) };
            app.pf_tab = 0;
        }
        "Select Previous Audio File" | "Select Next Audio File" => {
            let fs: Vec<PathBuf> = arranged(app).into_iter().flat_map(|g| g.1.into_iter().map(|f| f.0)).collect();
            if fs.is_empty() {
                return true;
            }
            let cur = app.pa.selected.iter().next().and_then(|s| fs.iter().position(|f| f == s));
            let i = match (cur, name.contains("Next")) {
                (None, _) => 0,
                (Some(i), true) => (i + 1).min(fs.len() - 1),
                (Some(i), false) => i.saturating_sub(1),
            };
            app.pa.selected = [fs[i].clone()].into();
            app.pa.sel_region = None;
        }
        "Show Audio File Details" => app.pa.details = true,
        "Hide Audio File Details" => app.pa.details = false,
        "Show All Regions" => app.pa.open = files(app).into_iter().map(|f| f.0).collect(),
        "Hide All Regions" => app.pa.open.clear(),
        "Select Used" => app.pa.selected = used(app),
        "Select Unused" => {
            let u = used(app);
            app.pa.selected = files(app).into_iter().map(|f| f.0).filter(|f| !u.contains(f)).collect();
        }
        "Rename…" => {
            if let Some(r) = app.pa.sel_region {
                let n = region_span(app, r).map(|x| x.0).unwrap_or_default();
                app.pa.rename = Some((RenameWhat::Region(r), n));
            } else if let Some(f) = app.pa.selected.iter().next().cloned() {
                let n = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                app.pa.rename = Some((RenameWhat::File(f), n));
            }
        }
        "Add Audio File…" => {
            if app.automated {
                return true;
            }
            crate::paadd::open(app);
        }
        "Add Region" => {
            let Some(f) = app.pa.selected.iter().next().cloned() else { return true };
            let secs = file_info(&f).map_or(0.0, |i| i.seconds);
            let n = app.pa.pool.iter().filter(|p| p.file == f).count() + files(app).iter().find(|x| x.0 == f).map_or(0, |x| x.1.len());
            let stem = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            app.pa.pool.push(PoolRegion { file: f.clone(), name: next_region_name(&stem, n), start: 0.0, len: secs });
            app.pa.open.insert(f);
            app.pa.sel_region = Some(RegionRef::Pool(app.pa.pool.len() - 1));
            app.dirty = true;
        }
        "Delete Files" => {
            if app.pa.sel_region.is_some() {
                delete_region(app);
            } else if !app.pa.selected.is_empty() {
                app.pa.confirm_delete = true;
            }
        }
        "Optimize Files…" => {
            if !app.pa.selected.is_empty() {
                app.pa.optimize_ms = Some(1000.0);
            }
        }
        "Backup Files" => {
            let mut n = 0;
            for f in app.pa.selected.clone() {
                let mut b = f.clone().into_os_string();
                b.push(".bak");
                if std::fs::copy(&f, PathBuf::from(b)).is_ok() {
                    n += 1;
                }
            }
            app.tell(format!("Backed up {n} file{}", if n == 1 { "" } else { "s" }));
        }
        "Copy/Convert Files…" => {
            if !app.pa.selected.is_empty() {
                let name = if app.pa.selected.len() == 1 { app.pa.selected.iter().next().and_then(|f| f.file_stem()).map(|n| n.to_string_lossy().to_string()).unwrap_or_default() } else { String::new() };
                let dest = app.pa.selected.iter().next().and_then(|f| f.parent()).map(|d| d.to_path_buf()).unwrap_or_default();
                app.pa.convert = Some(Convert { rate: crate::audio::rate(), bits: 24, move_refs: true, name, format: crate::share::FileType::Wave, dither: crate::share::Dither::None, stereo: StereoConv::Keep, dest });
            }
        }
        "Move Files out of Project" => move_out(app),
        "Save Region(s) As…" => save_regions(app),
        "Export Region Information" => export_regions(app),
        "Import Region Information" => import_regions(app),
        "Create Group…" => {
            if !app.pa.selected.is_empty() {
                app.pa.group_name = Some(default_group_name(app));
            }
        }
        "Delete Selected Audio File Groups" | "Delete Selected Groups" => {
            let sel = app.pa.selected.clone();
            app.pa.groups.retain(|g| g.1.is_disjoint(&sel));
        }
        _ => return false,
    }
    true
}

pub fn add_files(app: &mut App, fs: Vec<PathBuf>) {
    // (split files with Bounce Extensions as names' ends become one interleaved file: splitimport.rs)
    let fs = crate::splitimport::convert(app, fs);
    let have: BTreeSet<PathBuf> = files(app).into_iter().map(|f| f.0).collect();
    for f in fs {
        if !have.contains(&f) && !app.pa.added.contains(&f) {
            app.pa.added.push(f.clone());
        }
        app.pa.selected = [f].into();
    }
    app.dirty = true;
}

/// The name a new group starts with: the first selected region's (else the first selected
/// file's), as Logic's Group Files by Selection names it.
fn default_group_name(app: &App) -> String {
    if let Some((n, _, _)) = app.pa.sel_region.and_then(|r| region_span(app, r)) {
        return n;
    }
    app.pa.selected.iter().next().and_then(|f| f.file_stem()).map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| format!("Group {}", app.pa.groups.len() + 1))
}

/// Delete in the browser: a region goes; else, with groups shown by selection, the selected
/// files' groups; else nothing (files go with Delete Files).
fn delete_key(app: &mut App) -> bool {
    if app.pa.sel_region.is_some() {
        delete_region(app);
        return true;
    }
    let sel = app.pa.selected.clone();
    if app.pa.group == Group::Selection && app.pa.groups.iter().any(|g| !g.1.is_disjoint(&sel)) {
        app.pa.groups.retain(|g| g.1.is_disjoint(&sel));
        return true;
    }
    false
}

fn delete_region(app: &mut App) {
    match app.pa.sel_region.take() {
        Some(RegionRef::Placed(t, r)) => {
            app.checkpoint("Delete Region");
            if let Some(tr) = app.project.as_mut().and_then(|p| p.tracks.get_mut(t)) {
                if r < tr.regions.len() {
                    tr.regions.remove(r);
                }
            }
            app.after_edit();
        }
        Some(RegionRef::Pool(i)) => {
            if i < app.pa.pool.len() {
                app.pa.pool.remove(i);
            }
        }
        None => {}
    }
}

/// Delete Files: the files leave the project (their regions go, an undo step) and go to the
/// Trash.
fn delete_files(app: &mut App, to_trash: bool) {
    let sel = app.pa.selected.clone();
    app.checkpoint("Delete Files");
    if let Some(p) = app.project.as_mut() {
        for tr in p.tracks.iter_mut() {
            tr.regions.retain(|r| r.audio.as_ref().is_none_or(|a| !sel.contains(&a.file)));
        }
    }
    app.pa.pool.retain(|p| !sel.contains(&p.file));
    app.pa.added.retain(|f| !sel.contains(f));
    let n = sel.len();
    if to_trash {
        for f in &sel {
            if !app.pa.trash_on_close.contains(f) {
                app.pa.trash_on_close.push(f.clone());
            }
        }
    }
    app.pa.selected.clear();
    app.after_edit();
    app.tell(if to_trash { format!("{n} file{} will be moved to the Trash when the project closes", if n == 1 { "" } else { "s" }) } else { "Removed from the project".to_string() });
}

/// The Audio File menu's file items as Logic words them for the selection: "Move File out of
/// Project" for one file, "Move Files out of Project" for several (Delete, Optimize, Backup and
/// Copy/Convert likewise).
pub fn file_wording(item: &str, selected: usize) -> String {
    if selected == 1 && ["Delete Files", "Optimize Files…", "Backup Files", "Copy/Convert Files…", "Move Files out of Project"].contains(&item) {
        item.replacen("Files", "File", 1)
    } else {
        item.to_string()
    }
}

/// The files Delete Files marked for the Trash that the project (after any Undo) no longer uses.
pub fn due_for_trash(pending: &[PathBuf], used: &BTreeSet<PathBuf>) -> Vec<PathBuf> {
    pending.iter().filter(|f| !used.contains(*f)).cloned().collect()
}

/// The project closes (or the app quits): Delete Files' files go to the Trash.
pub fn project_closed(app: &mut App) {
    let pending = std::mem::take(&mut app.pa.trash_on_close);
    if pending.is_empty() {
        return;
    }
    let used: BTreeSet<PathBuf> = app.project.iter().flat_map(|p| p.tracks.iter()).flat_map(|t| t.regions.iter()).filter_map(|r| r.audio.as_ref().map(|a| a.file.clone())).chain(app.pa.added.iter().cloned()).collect();
    for f in due_for_trash(&pending, &used) {
        let _ = trash(&f);
    }
}

/// Moves a file to the desktop's Trash (freedesktop: ~/.local/share/Trash).
pub fn trash(f: &Path) -> std::io::Result<()> {
    let base = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share"))).ok_or(std::io::ErrorKind::NotFound)?;
    let dir = base.join("Trash");
    std::fs::create_dir_all(dir.join("files"))?;
    std::fs::create_dir_all(dir.join("info"))?;
    let name = f.file_name().ok_or(std::io::ErrorKind::InvalidInput)?.to_string_lossy().to_string();
    let mut dest = dir.join("files").join(&name);
    let mut k = 1;
    while dest.exists() {
        dest = dir.join("files").join(format!("{k} {name}"));
        k += 1;
    }
    let abs = std::fs::canonicalize(f)?;
    if std::fs::rename(f, &dest).is_err() {
        std::fs::copy(f, &dest)?;
        std::fs::remove_file(f)?;
    }
    let n = dest.file_name().unwrap_or_default().to_string_lossy().to_string();
    std::fs::write(dir.join("info").join(format!("{n}.trashinfo")), format!("[Trash Info]\nPath={}\nDeletionDate={}\n", abs.display(), "2026-01-01T00:00:00"))?;
    Ok(())
}

/// Every region (and the undo history's copies) pointing at `from` points at `to`.
fn repoint(app: &mut App, from: &Path, to: &Path) {
    repoint_one(app, from, to);
    // (every other open project using the file follows it too)
    crate::projects::for_each_parked(|o| {
        if uses_file(o, from) {
            repoint_one(o, from, to);
            o.dirty = true;
        }
    });
}

/// Does the project use `f` (a region on it, or added to its Project Audio Browser)?
pub fn uses_file(app: &App, f: &Path) -> bool {
    app.project.iter().flat_map(|p| p.tracks.iter()).flat_map(|t| t.regions.iter()).any(|r| r.audio.as_ref().is_some_and(|a| a.file == f)) || app.pa.added.iter().any(|x| x == f)
}

fn repoint_one(app: &mut App, from: &Path, to: &Path) {
    let fix = |p: &mut lg_core::Project| {
        for tr in p.tracks.iter_mut() {
            for r in tr.regions.iter_mut() {
                if let Some(a) = r.audio.as_mut() {
                    if a.file == from {
                        a.file = to.to_path_buf();
                    }
                }
            }
        }
    };
    if let Some(p) = app.project.as_mut() {
        fix(p);
    }
    for (_, p, _) in app.undo.iter_mut().chain(app.redo.iter_mut()) {
        fix(p);
    }
    for r in app.audio_edit.regions.values_mut() {
        if r.file == from {
            r.file = to.to_path_buf();
        }
    }
    for pr in app.pa.pool.iter_mut() {
        if pr.file == from {
            pr.file = to.to_path_buf();
        }
    }
    for f in app.pa.added.iter_mut() {
        if f == from {
            *f = to.to_path_buf();
        }
    }
    for g in app.pa.groups.iter_mut() {
        if g.1.remove(from) {
            g.1.insert(to.to_path_buf());
        }
    }
    if app.pa.open.remove(from) {
        app.pa.open.insert(to.to_path_buf());
    }
    if app.pa.selected.remove(from) {
        app.pa.selected.insert(to.to_path_buf());
    }
    app.pa.info_cache.remove(from);
}

fn rename_done(app: &mut App, what: RenameWhat, name: String) {
    let name = name.trim().to_string();
    if name.is_empty() {
        return;
    }
    match what {
        RenameWhat::Region(RegionRef::Placed(t, r)) => {
            app.checkpoint("Rename Region");
            if let Some(rg) = app.project.as_mut().and_then(|p| p.tracks.get_mut(t)).and_then(|tr| tr.regions.get_mut(r)) {
                rg.name = name;
            }
            app.after_edit();
        }
        RenameWhat::Region(RegionRef::Pool(i)) => {
            if let Some(p) = app.pa.pool.get_mut(i) {
                p.name = name;
            }
        }
        RenameWhat::File(f) => {
            let ext = f.extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
            let to = f.with_file_name(format!("{}{ext}", name.replace('/', "-")));
            if to == f {
                return;
            }
            if to.exists() {
                app.tell("A file with that name is already there");
                return;
            }
            match std::fs::rename(&f, &to) {
                Ok(()) => {
                    repoint(app, &f, &to);
                    app.dirty = true;
                    app.load_engine();
                }
                Err(e) => app.tell(format!("Couldn't rename the file: {e}")),
            }
        }
    }
}

/// Writes a WAV (16 or 24 bit PCM) at `rate` from channels at `src_rate`.
pub fn write_wav(path: &Path, channels: &[Vec<f32>], src_rate: u32, rate: u32, bits: u16) -> std::io::Result<()> {
    let ch = channels.len().max(1);
    let frames = channels.first().map_or(0, |c| c.len());
    let out_frames = (frames as f64 * rate as f64 / src_rate.max(1) as f64) as usize;
    let bps = (bits / 8) as usize;
    let data_len = out_frames * ch * bps;
    let mut b = Vec::with_capacity(44 + data_len);
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&(ch as u16).to_le_bytes());
    b.extend_from_slice(&rate.to_le_bytes());
    b.extend_from_slice(&((rate as usize * ch * bps) as u32).to_le_bytes());
    b.extend_from_slice(&((ch * bps) as u16).to_le_bytes());
    b.extend_from_slice(&bits.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&(data_len as u32).to_le_bytes());
    for k in 0..out_frames {
        let src = k as f64 * src_rate as f64 / rate as f64;
        let i = src as usize;
        let t = (src - i as f64) as f32;
        for c in channels.iter().take(ch) {
            let a = c.get(i).copied().unwrap_or(0.0);
            let z = c.get(i + 1).copied().unwrap_or(a);
            let x = (a * (1.0 - t) + z * t).clamp(-1.0, 1.0);
            if bits == 24 {
                let v = (x * 8_388_607.0) as i32;
                b.extend_from_slice(&v.to_le_bytes()[..3]);
            } else {
                b.extend_from_slice(&((x * 32767.0) as i16).to_le_bytes());
            }
        }
    }
    std::fs::write(path, b)
}

/// A file's audio for Copy/Convert: PCM (WAV / AIFF) as it is, compressed files (MP3, AAC,
/// Apple Lossless, FLAC, CAF…) decoded as the engine plays them (stereo, at its rate).
pub fn read_any(f: &Path) -> Option<lg_synth::wav::Audio> {
    if let Ok(a) = lg_synth::wav::read_audio(f) {
        return Some(a);
    }
    let v = crate::audio::load_audio(f)?;
    Some(deinterleaved(&v, crate::audio::rate()))
}

/// Interleaved stereo samples as an Audio (two channels).
pub fn deinterleaved(v: &[f32], rate: u32) -> lg_synth::wav::Audio {
    let l = v.iter().step_by(2).copied().collect();
    let r = v.iter().skip(1).step_by(2).copied().collect();
    lg_synth::wav::Audio { rate, channels: vec![l, r], loop_points: None, root: None }
}

fn convert(app: &mut App, c: Convert) {
    if app.automated || c.dest.as_os_str().is_empty() {
        return;
    }
    let dir = c.dest.clone();
    let mut n = 0;
    for f in app.pa.selected.clone() {
        let Some(a) = read_any(&f) else { continue };
        let stem = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let stem = if c.name.trim().is_empty() { stem } else { c.name.trim().replace('/', "-") };
        let parts = stereo_convert(&a.channels, c.stereo);
        let single = parts.len() == 1;
        let mut first = None;
        for (suffix, chans) in parts {
            let to = dir.join(format!("{stem}{suffix}.{}", c.format.ext()));
            if to == f {
                continue;
            }
            let out: Vec<Vec<f32>> = chans
                .iter()
                .enumerate()
                .map(|(k, ch)| {
                    let mut x = crate::share::convert_rate(ch, a.rate, c.rate);
                    if c.bits < 32 {
                        crate::share::dither(&mut x, c.bits, c.dither, k as u64 + 1);
                    }
                    x
                })
                .collect();
            if crate::share::write_pcm(&to, &out, c.rate, c.format, c.bits, None).is_ok() {
                n += 1;
                first.get_or_insert(to);
            }
        }
        // (the regions now play the copy: their offsets follow the new rate)
        if let (true, true, Some(to)) = (c.move_refs, single, first) {
            let ratio = c.rate as f64 / a.rate.max(1) as f64;
            for (_, r) in app.audio_edit.regions.iter_mut() {
                if r.file == f {
                    r.offset = (r.offset as f64 * ratio) as usize;
                }
            }
            repoint(app, &f, &to);
        }
    }
    app.load_engine();
    app.tell(format!("Converted {n} file{}", if n == 1 { "" } else { "s" }));
}

/// The regions chosen (the selected region, else every region of the selected files) as
/// (file, name, start, length) in seconds.
fn chosen_regions(app: &mut App) -> Vec<(PathBuf, String, f64, f64)> {
    if let Some(r) = app.pa.sel_region {
        let file = files(app).into_iter().find(|f| f.1.contains(&r)).map(|f| f.0);
        return file.into_iter().filter_map(|f| region_span(app, r).map(|(n, s, l)| (f, n, s, l))).collect();
    }
    let mut out = Vec::new();
    for (f, regs) in files(app) {
        if app.pa.selected.contains(&f) {
            for r in regs {
                if let Some((n, s, l)) = region_span(app, r) {
                    out.push((f.clone(), n, s, l));
                }
            }
        }
    }
    out
}

/// Audio File ▸ Save Region(s) As…: each region as an audio file of its own.
fn save_regions(app: &mut App) {
    let regs = chosen_regions(app);
    if regs.is_empty() {
        app.tell("Select a region or a file with regions first");
        return;
    }
    let dir = if app.automated { std::env::var_os("LG_SAVE_REGIONS").map(PathBuf::from) } else { kn_ui::files::FileDialog::new().set_title("Save Region(s) As").pick_folder() };
    let Some(dir) = dir else { return };
    let mut n = 0;
    for (f, name, start, len) in regs {
        let Ok(a) = lg_synth::wav::read_audio(&f) else { continue };
        let (from, to) = slice_frames(a.rate, start, len, a.channels.first().map_or(0, |c| c.len()));
        let chans: Vec<Vec<f32>> = a.channels.iter().map(|c| c[from..to.min(c.len())].to_vec()).collect();
        if write_wav(&dir.join(format!("{}.wav", name.replace('/', "-"))), &chans, a.rate, a.rate, 24).is_ok() {
            n += 1;
        }
    }
    app.tell(format!("Saved {n} region{} as audio files", if n == 1 { "" } else { "s" }));
}

/// A region's frames in its file.
pub fn slice_frames(rate: u32, start: f64, len: f64, total: usize) -> (usize, usize) {
    let a = ((start * rate as f64) as usize).min(total);
    let b = (((start + len) * rate as f64) as usize).clamp(a, total);
    (a, b)
}

fn move_out(app: &mut App) {
    if app.automated || app.pa.selected.is_empty() {
        return;
    }
    let Some(dir) = kn_ui::files::FileDialog::new().set_title("Move Files to").pick_folder() else { return };
    let sel = app.pa.selected.clone();
    move_files(app, &sel.into_iter().collect::<Vec<_>>(), &dir);
}

/// Moves `files` into `dir` (not over a file there); the regions using them follow.
pub fn move_files(app: &mut App, files: &[PathBuf], dir: &Path) {
    let mut n = 0;
    for f in files.iter().cloned() {
        let Some(name) = f.file_name() else { continue };
        let to = dir.join(name);
        if to.exists() {
            continue;
        }
        let ok = std::fs::rename(&f, &to).is_ok() || (std::fs::copy(&f, &to).is_ok() && std::fs::remove_file(&f).is_ok());
        if ok {
            repoint(app, &f, &to);
            n += 1;
        }
    }
    app.dirty = true;
    app.load_engine();
    app.tell(format!("Moved {n} file{}", if n == 1 { "" } else { "s" }));
}

/// Optimize Files: each selected file keeps only the parts its regions use (with a second's
/// margin), written as a new file next to it; the regions follow.
/// Optimize: each file cut to the part its regions use plus `keep_ms` either side, written over
/// the file (destructive: no undo; the name stays, the file shrinks).
fn optimize(app: &mut App, keep_ms: f32) {
    let margin = keep_ms as f64 / 1000.0;
    let sel = app.pa.selected.clone();
    let all = files(app);
    let mut n = 0;
    for (f, regions) in all.into_iter().filter(|x| sel.contains(&x.0)) {
        if regions.is_empty() {
            continue;
        }
        let Ok(a) = lg_synth::wav::read_audio(&f) else { continue };
        let rate = a.rate as f64;
        let spans: Vec<(f64, f64)> = regions.iter().filter_map(|r| region_span(app, *r).map(|x| (x.1, x.1 + x.2))).collect();
        let lo = spans.iter().map(|s| s.0).fold(f64::MAX, f64::min).max(0.0);
        let hi = spans.iter().map(|s| s.1).fold(0.0, f64::max);
        let (lo_f, hi_f) = ((((lo - margin).max(0.0)) * rate) as usize, (((hi + margin) * rate) as usize).min(a.frames()));
        if lo_f == 0 && hi_f >= a.frames() {
            continue;
        }
        // (placed regions without an offset start at the file's start: keep them so: the file's start stays)
        let placed_no_offset: Vec<(usize, usize)> = regions.iter().filter_map(|r| if let RegionRef::Placed(t, k) = r { (!app.audio_edit.regions.contains_key(&(*t, *k))).then_some((*t, *k)) } else { None }).collect();
        let lo_f = if placed_no_offset.is_empty() { lo_f } else { 0 };
        if lo_f == 0 && hi_f >= a.frames() {
            continue;
        }
        let chans: Vec<Vec<f32>> = a.channels.iter().map(|c| c[lo_f.min(c.len())..hi_f.min(c.len())].to_vec()).collect();
        // (a WAV file is rewritten in place; another format becomes a WAV of the same name)
        let wav = f.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"));
        let to = if wav { f.clone() } else { f.with_extension("wav") };
        let tmp = f.with_file_name(format!(".{}.optimizing", f.file_name().unwrap_or_default().to_string_lossy()));
        if write_wav(&tmp, &chans, a.rate, a.rate, 24).is_err() || std::fs::rename(&tmp, &to).is_err() {
            let _ = std::fs::remove_file(&tmp);
            continue;
        }
        for r in app.audio_edit.regions.values_mut() {
            if r.file == f {
                r.offset = r.offset.saturating_sub(lo_f);
            }
        }
        for p in app.pa.pool.iter_mut() {
            if p.file == f {
                p.start = (p.start - lo_f as f64 / rate).max(0.0);
            }
        }
        if to != f {
            repoint(app, &f, &to);
        }
        n += 1;
    }
    app.load_engine();
    app.tell(format!("Optimized {n} file{}", if n == 1 { "" } else { "s" }));
}

fn sidecar(f: &Path) -> PathBuf {
    let mut s = f.as_os_str().to_owned();
    s.push(".regions.txt");
    PathBuf::from(s)
}

/// Export Region Information: the selected files' regions (name, start, length) are kept with
/// the file (a "<file>.regions.txt" beside it), for other projects to import.
fn export_regions(app: &mut App) {
    let sel = app.pa.selected.clone();
    let mut n = 0;
    for (f, regions) in files(app).into_iter().filter(|x| sel.contains(&x.0)) {
        let body: String = regions.iter().filter_map(|r| region_span(app, *r)).map(|(name, s, l)| format!("{s:.6}\t{l:.6}\t{name}\n")).collect();
        if std::fs::write(sidecar(&f), format!("# Bramble Studio region information\n{body}")).is_ok() {
            n += 1;
        }
    }
    app.tell(format!("Exported the regions of {n} file{}", if n == 1 { "" } else { "s" }));
}

fn import_regions(app: &mut App) {
    let mut n = 0;
    for f in app.pa.selected.clone() {
        let Ok(t) = std::fs::read_to_string(sidecar(&f)) else { continue };
        for l in t.lines().filter(|l| !l.starts_with('#')) {
            let mut it = l.splitn(3, '\t');
            let (Some(s), Some(len), Some(name)) = (it.next().and_then(|x| x.parse().ok()), it.next().and_then(|x| x.parse().ok()), it.next()) else { continue };
            if !app.pa.pool.iter().any(|p| p.file == f && p.name == name) {
                app.pa.pool.push(PoolRegion { file: f.clone(), name: name.to_string(), start: s, len });
                n += 1;
            }
        }
        app.pa.open.insert(f);
    }
    app.tell(format!("Imported {n} region{}", if n == 1 { "" } else { "s" }));
}

/// Keys while the Project Audio Browser has the key focus (clicked last): its group's key commands.
pub fn key_press(app: &mut App, key: egui::Key, m: egui::Modifiers) -> bool {
    let over = crate::focus::clicked_in(app, app.pa.rect) && (app.pa.window || (app.right_pane == Some(crate::app::RightPane::Files) && app.pf_tab == 0));
    if !over {
        return false;
    }
    if app.pa.rename.is_some() {
        return false;
    }
    // Space: plays or stops the selected file or region (the browser has key focus)
    if key == egui::Key::Space && !m.command && !m.shift && !m.alt {
        if let Some((id, path, seg)) = selection_id(app) {
            let (vol, cyc) = (crate::afepreview::routed_gain(app, &path, app.pa.volume), app.pa.cycle);
            crate::preview::toggle(app, &id, &path, vol, seg, cyc);
            return true;
        }
    }
    // Delete (or Backspace): the selected region, else the selected groups
    if matches!(key, egui::Key::Delete | egui::Key::Backspace) && !m.command && !m.shift && !m.alt && delete_key(app) {
        return true;
    }
    // ⌘C then ⌘V on a file: a new region of it
    if m.command && !m.shift && !m.alt {
        if key == egui::Key::C && !app.pa.selected.is_empty() {
            app.pa.copied = app.pa.selected.iter().next().cloned();
            return true;
        }
        if key == egui::Key::V {
            if let Some(f) = app.pa.copied.clone() {
                app.pa.selected = [f].into_iter().collect();
                app.pa.sel_region = None;
                return command(app, "Add Region");
            }
        }
    }
    for b in crate::keymap::bindings().iter().filter(|b| b.area == "Project Audio") {
        if b.key == key && b.cmd == m.command && b.alt == m.alt && b.shift == m.shift {
            let c = b.command.clone();
            return command(app, &c);
        }
    }
    false
}

/// Where a press on the waveform bar starts playing: the seconds under the pointer.
fn hold_start(x: f32, left: f32, width: f32, secs: f64) -> f64 {
    ((x - left) / width.max(1.0)).clamp(0.0, 1.0) as f64 * secs
}

/// The pane (Project Files ▸ Project, or the window).
pub fn show(app: &mut App, ui: &mut egui::Ui, area: Rect) {
    app.pa.rect = Some(area);
    if app.pa.volume == 0.0 {
        app.pa.volume = 0.8;
    }
    let p = ui.painter_at(area);
    p.rect_filled(area, 0.0, look::pane_bg());
    // ---- the local menus, then Play, Cycle and the volume
    let bar = Rect::from_min_size(area.min, vec2(area.width(), 28.0));
    ui.scope_builder(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(8.0, 2.0))).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
        local_menus(app, ui);
    });
    let tools = Rect::from_min_size(pos2(area.min.x, bar.max.y), vec2(area.width(), 30.0));
    let play = Rect::from_min_size(pos2(tools.min.x + 8.0, tools.min.y + 3.0), vec2(26.0, 24.0));
    let now = app.ctx.input(|i| i.time);
    let sel_id = selection_id(app);
    let playing = sel_id.as_ref().is_some_and(|(id, _, _)| app.preview.is_playing(id, now));
    let pr = ui.interact(play, ui.scope_id().with("pa-play"), Sense::click()).on_hover_text("Play the selected file or region");
    p.rect_filled(play, 5.0, if playing { look::accent() } else { look::group_bg() });
    crate::glyphs::paint(&p, play, if playing { crate::glyphs::ph_fill::STOP } else { crate::glyphs::ph_fill::PLAY }, 13.0, if playing { Color32::WHITE } else { look::text() });
    // (Control-click: Auto-select Channel Strip / Preview Channel Strip, as the Audio File Editor's)
    egui::Popup::context_menu(&pr).show_fit(crate::afepreview::menu);
    if pr.clicked() {
        if let Some((id, path, seg)) = sel_id.clone() {
            let (vol, cyc) = (crate::afepreview::routed_gain(app, &path, app.pa.volume), app.pa.cycle);
            crate::preview::toggle(app, &id, &path, vol, seg, cyc);
        }
    }
    let cyc = Rect::from_min_size(pos2(play.max.x + 4.0, play.min.y), vec2(26.0, 24.0));
    let cr = ui.interact(cyc, ui.scope_id().with("pa-cycle"), Sense::click()).on_hover_text("Cycle: loop the playback");
    p.rect_filled(cyc, 5.0, if app.pa.cycle { look::cycle() } else { look::group_bg() });
    crate::glyphs::paint(&p, cyc, crate::glyphs::ph::REPEAT, 13.0, if app.pa.cycle { Color32::BLACK } else { look::text() });
    if cr.clicked() {
        app.pa.cycle = !app.pa.cycle;
    }
    // Import Audio (at the right): the Add Audio File dialog
    let imp = Rect::from_min_size(pos2(tools.max.x - 34.0, play.min.y), vec2(26.0, 24.0));
    let ir = ui.interact(imp, ui.scope_id().with("pa-import"), Sense::click()).on_hover_text("Import Audio");
    p.rect_filled(imp, 5.0, if ir.hovered() { look::button_on() } else { look::group_bg() });
    crate::glyphs::paint(&p, imp, crate::glyphs::ph::FILE_PLUS, 13.0, look::text());
    if ir.clicked() {
        crate::paadd::open(app);
    }
    let vol_r = Rect::from_min_max(pos2(cyc.max.x + 12.0, tools.min.y + 5.0), pos2((cyc.max.x + 140.0).min(tools.max.x - 44.0), tools.max.y - 5.0));
    crate::glyphs::paint(&p, Rect::from_min_size(vol_r.min - vec2(2.0, 0.0), vec2(14.0, vol_r.height())), crate::glyphs::ph::SPEAKER_HIGH, 11.0, look::text_dim());
    let mut v = app.pa.volume;
    if ui.put(Rect::from_min_max(vol_r.min + vec2(14.0, 0.0), vol_r.max), egui::Slider::new(&mut v, 0.0..=1.5).show_value(false)).on_hover_text("Preview volume").changed() {
        app.pa.volume = v;
        app.preview.set_volume(v);
    }
    p.hline(area.x_range(), tools.max.y, Stroke::new(1.0, look::line()));
    // ---- the column headers
    let hdr = Rect::from_min_size(pos2(area.min.x, tools.max.y + 1.0), vec2(area.width(), 20.0));
    p.rect_filled(hdr, 0.0, look::list_header());
    let w = area.width();
    let (icon_x, name_x, info_x, bpm_x) = (area.min.x + 20.0, area.min.x + 56.0, area.min.x + w * 0.42, area.max.x - 44.0);
    for (x, t) in [(icon_x, "Icon"), (name_x, "Name"), (info_x, "Info"), (bpm_x, "Bpm")] {
        p.text(pos2(x, hdr.center().y), Align2::LEFT_CENTER, t, look::semibold(10.5), look::text_dim());
    }
    let list = Rect::from_min_max(pos2(area.min.x, hdr.max.y + 1.0), area.max);
    // ---- the rows
    let groups = arranged(app);
    if groups.iter().all(|g| g.1.is_empty()) {
        p.text(list.center(), Align2::CENTER_CENTER, "No audio files in the project\n(Audio File ▸ Add Audio File…, or drag files here)", look::regular(12.0), look::text_dim());
    }
    let mut rows: Vec<Row> = Vec::new();
    for (g, fs) in &groups {
        if app.pa.group != Group::None {
            rows.push(Row::Heading(g.clone()));
        }
        for (f, regions) in fs {
            rows.push(Row::File(f.clone(), regions.clone()));
            if app.pa.open.contains(f) {
                for r in regions {
                    rows.push(Row::Region(f.clone(), *r));
                }
            }
        }
    }
    let row_h = if app.pa.details { 36.0 } else { 22.0 };
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
    let mut clicked: Option<(Row, bool, bool)> = None;
    let mut dbl: Option<Row> = None;
    let mut drag_start: Option<Row> = None;
    egui::ScrollArea::vertical().id_salt("pa-list").auto_shrink([false, false]).show_rows(&mut child, row_h, rows.len(), |ui, range| {
        for k in range.clone() {
            let row = rows[k].clone();
            let (r, resp) = ui.allocate_exact_size(vec2(list.width(), row_h), Sense::click_and_drag());
            let pp = ui.painter().clone();
            match &row {
                Row::Heading(g) => {
                    pp.rect_filled(r, 0.0, look::header_bg());
                    pp.text(pos2(r.min.x + 8.0, r.center().y), Align2::LEFT_CENTER, g, look::semibold(11.5), look::text());
                }
                Row::File(f, regions) => {
                    let sel = app.pa.selected.contains(f) && app.pa.sel_region.is_none();
                    if sel {
                        pp.rect_filled(r, 0.0, look::list_selected());
                    } else {
                        look::paint_list_row(&pp, r, k);
                    }
                    let open = app.pa.open.contains(f);
                    if !regions.is_empty() {
                        let tri = Rect::from_center_size(pos2(r.min.x + 10.0, r.center().y), vec2(14.0, 14.0));
                        crate::glyphs::paint(&pp, tri, if open { crate::glyphs::ph_fill::CARET_DOWN } else { crate::glyphs::ph_fill::CARET_RIGHT }, 10.0, look::text_dim());
                        if ui.interact(tri, ui.scope_id().with(("pa-tri", k)), Sense::click()).clicked() {
                            if open {
                                app.pa.open.remove(f);
                            } else {
                                app.pa.open.insert(f.clone());
                            }
                        }
                    }
                    // the Icon column: missing, follows the project tempo, has tempo information
                    let icon_r = Rect::from_center_size(pos2(icon_x + 6.0, r.center().y), vec2(14.0, 14.0));
                    let follows = regions.iter().any(|x| matches!(x, RegionRef::Placed(t, k) if app.audio_edit.regions.get(&(*t, *k)).is_some_and(|a| a.follow)));
                    let (glyph, col, tip) = if missing(f) {
                        (crate::glyphs::ph::WARNING, look::record_red(), "Missing file")
                    } else if is_compressed(f) {
                        (crate::glyphs::ph::FILE_ZIP, look::accent(), "Compressed audio file")
                    } else if follows {
                        (crate::glyphs::ph::METRONOME, look::accent(), "Follows the project tempo")
                    } else if original_bpm(app, f).is_some() {
                        (crate::glyphs::ph::CLOCK, look::text_dim(), "Has tempo information")
                    } else {
                        (crate::glyphs::ph::WAVEFORM, look::text_dim(), "Audio file")
                    };
                    crate::glyphs::paint(&pp, icon_r, glyph, 12.0, col);
                    ui.interact(icon_r, ui.scope_id().with(("pa-icon", k)), Sense::hover()).on_hover_text(tip);
                    let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    let name_clip = Rect::from_min_max(r.min, pos2(info_x - 6.0, r.max.y));
                    // (with the details shown: the file's path under its name)
                    let name_y = if app.pa.details { r.min.y + 11.0 } else { r.center().y };
                    let nr = pp.with_clip_rect(name_clip).text(pos2(name_x, name_y), Align2::LEFT_CENTER, &name, look::regular(12.0), look::text());
                    if app.pa.details {
                        let dir = f.parent().map(|d| d.display().to_string()).unwrap_or_default();
                        pp.with_clip_rect(name_clip).text(pos2(name_x, r.max.y - 9.0), Align2::LEFT_CENTER, &dir, look::regular(10.0), look::text_dim());
                    }
                    ui.interact(Rect::from_min_max(pos2(name_x, r.min.y), pos2(info_x - 6.0, r.max.y)), ui.scope_id().with(("pa-path", k)), Sense::hover()).on_hover_text(f.display().to_string());
                    // (a Broadcast Wave timestamp: a clock after the name)
                    if crate::bwf::timestamp(f).is_some() && nr.max.x + 16.0 < info_x {
                        crate::glyphs::paint(&pp, Rect::from_center_size(pos2(nr.max.x + 9.0, r.center().y), vec2(12.0, 12.0)), crate::glyphs::ph::CLOCK, 10.0, look::text_dim());
                    }
                    let fi = info(app, f);
                    let info_r = Rect::from_min_max(pos2(info_x, r.min.y + 2.0), pos2(bpm_x - 8.0, r.max.y - 2.0));
                    // (a surround file's indicator beside its sample rate and bit depth: surrind.rs)
                    if let Some(sf) = fi.as_ref().and_then(|i| crate::surrind::format_of_channels(i.channels as usize, app.sur.format)) {
                        crate::surrind::paint(&pp, pos2(info_r.min.x - 10.0, r.center().y), 11.0, sf, look::text_dim());
                    }
                    match &fi {
                        Some(i) => {
                            let secs = i.seconds.max(0.001);
                            let bar_r = if app.pa.details { Rect::from_min_max(pos2(info_r.min.x, info_r.min.y + 14.0), info_r.max) } else { info_r.shrink2(vec2(0.0, 4.0)) };
                            pp.rect_filled(bar_r, 2.0, look::lane_bg());
                            for rr in regions {
                                if let Some((_, s, l)) = region_span(app, *rr) {
                                    let a = bar_r.min.x + (s / secs).clamp(0.0, 1.0) as f32 * bar_r.width();
                                    let b = bar_r.min.x + ((s + l) / secs).clamp(0.0, 1.0) as f32 * bar_r.width();
                                    pp.rect_filled(Rect::from_min_max(pos2(a, bar_r.min.y), pos2(b.max(a + 1.0), bar_r.max.y)), 1.0, look::region_color(TrackKind::Audio).gamma_multiply(0.85));
                                }
                            }
                            if app.pa.details {
                                pp.with_clip_rect(info_r).text(info_r.left_top(), Align2::LEFT_TOP, i.text(), look::regular(10.5), look::text_dim());
                                // press and hold the waveform: plays from that point until the release
                                let hold = ui.interact(bar_r, ui.scope_id().with(("pa-wave", k)), Sense::drag());
                                let now = ui.input(|i| i.time);
                                let hid = format!("{}#hold", f.display());
                                if hold.hovered() && ui.input(|i| i.pointer.primary_pressed()) {
                                    if let Some(x) = ui.input(|i| i.pointer.interact_pos()) {
                                        let from = hold_start(x.x, bar_r.min.x, bar_r.width(), secs);
                                        let (vol, cyc) = (crate::afepreview::routed_gain(app, &f, app.pa.volume), app.pa.cycle);
                                        crate::preview::toggle(app, &hid, f, vol, Some((from, secs - from)), cyc);
                                    }
                                } else if !ui.input(|i| i.pointer.primary_down()) && app.preview.is_playing(&hid, now) {
                                    app.preview.stop();
                                }
                                // the waveform overview
                                if let Some(ov) = overview(app, f) {
                                    let n = ov.len().max(1);
                                    for (k, (lo, hi)) in ov.iter().enumerate() {
                                        let x = bar_r.min.x + k as f32 / n as f32 * bar_r.width();
                                        let c = bar_r.center().y;
                                        let h = bar_r.height() / 2.0;
                                        pp.vline(x, (c - hi * h)..=(c - lo * h), Stroke::new(1.0, look::text().gamma_multiply(0.6)));
                                    }
                                }
                            } else {
                                resp.clone().on_hover_text(i.text());
                            }
                        }
                        None => {
                            pp.text(info_r.left_center(), Align2::LEFT_CENTER, "File not found", look::regular(11.0), look::record_red());
                        }
                    }
                    if let Some(b) = original_bpm(app, f) {
                        pp.text(pos2(bpm_x, r.center().y), Align2::LEFT_CENTER, format!("{b:.0}"), look::regular(11.5), look::text());
                    }
                }
                Row::Region(f, rr) => {
                    let sel = app.pa.sel_region == Some(*rr);
                    if sel {
                        pp.rect_filled(r, 0.0, look::list_selected());
                    }
                    if let Some((name, s, l)) = region_span(app, *rr) {
                        let placed = matches!(rr, RegionRef::Placed(..));
                        // (regions not used in the Tracks area: red)
                        let unused = Color32::from_rgb(0xe0, 0x4a, 0x3c);
                        pp.rect_filled(Rect::from_center_size(pos2(name_x + 4.0, r.center().y), vec2(8.0, 8.0)), 2.0, if placed { look::region_color(TrackKind::Audio) } else { unused });
                        let nr = pp.with_clip_rect(Rect::from_min_max(r.min, pos2(info_x - 6.0, r.max.y))).text(pos2(name_x + 14.0, r.center().y), Align2::LEFT_CENTER, &name, look::regular(11.5), if placed { look::text() } else { unused });
                        // (a region of a compressed file: its symbol after the name)
                        if is_compressed(f) && nr.max.x + 16.0 < info_x {
                            crate::glyphs::paint(&pp, Rect::from_center_size(pos2(nr.max.x + 9.0, r.center().y), vec2(12.0, 12.0)), crate::glyphs::ph::FILE_ZIP, 10.0, look::accent());
                        }
                        let secs = info(app, f).map_or(1.0, |i| i.seconds.max(0.001));
                        let bar_r = Rect::from_min_max(pos2(info_x, r.min.y + 6.0), pos2(bpm_x - 8.0, r.max.y - 6.0));
                        pp.rect_stroke(bar_r, 1.0, Stroke::new(1.0, look::line()), egui::StrokeKind::Inside);
                        let a = bar_r.min.x + (s / secs).clamp(0.0, 1.0) as f32 * bar_r.width();
                        let b = bar_r.min.x + ((s + l) / secs).clamp(0.0, 1.0) as f32 * bar_r.width();
                        pp.rect_filled(Rect::from_min_max(pos2(a, bar_r.min.y), pos2(b.max(a + 1.0), bar_r.max.y)), 1.0, look::region_color(TrackKind::Audio));
                    }
                }
            }
            if resp.clicked() {
                let m = ui.input(|i| i.modifiers);
                clicked = Some((row.clone(), m.shift, m.command));
            }
            if resp.double_clicked() {
                dbl = Some(row.clone());
            }
            if resp.drag_started() {
                drag_start = Some(row.clone());
            }
            if !matches!(row, Row::Heading(_)) {
                resp.context_menu_fit(|ui| {
                    if !matches!(row, Row::Heading(_)) && clicked.is_none() {
                        select_row(app, &row, false, false);
                    }
                    for c in ["Add Region", "Rename…", "Delete Files", "Backup Files", "Copy/Convert Files…", "Save Region(s) As…", "Export Region Information", "Import Region Information"] {
                        if ui.button(c).clicked() {
                            command(app, c);
                            ui.close();
                        }
                    }
                    // (Remove Silence: for a region placed in the Tracks area; audio8.rs)
                    let placed = if let Row::Region(_, RegionRef::Placed(t, r)) = &row { Some((*t, *r)) } else { None };
                    if ui.add_enabled(placed.is_some(), egui::Button::new("Remove Silence…")).clicked() {
                        crate::audio8::remove_silence_from_browser(app, placed);
                        ui.close();
                    }
                    if ui.button("Show File in Finder").clicked() {
                        if let Row::File(f, _) | Row::Region(f, _) = &row {
                            reveal(f);
                        }
                        ui.close();
                    }
                });
            }
        }
        look::stripe_after(ui, row_h, range.end);
    });
    if let Some((row, shift, cmd)) = clicked {
        select_row(app, &row, shift, cmd);
    }
    if let Some(row) = dbl {
        // a placed region: select it in the Tracks area; a file: show its regions
        match row {
            Row::Region(_, RegionRef::Placed(t, r)) => {
                app.selected_track = Some(t);
                app.selected_region = Some((t, r));
                app.selected_regions = vec![(t, r)];
                // Option-double-click: the region in the Audio File Editor
                if app.ctx.input(|i| i.modifiers.alt) {
                    crate::audioedit::command(app, "Open Audio File Editor…");
                }
            }
            // a file's name: rename it
            Row::File(f, _) => {
                app.pa.selected = [f].into_iter().collect();
                app.pa.sel_region = None;
                command(app, "Rename…");
            }
            _ => {}
        }
    }
    if let Some(row) = drag_start {
        let item = match &row {
            Row::File(f, _) => Some((f.clone(), None)),
            Row::Region(f, rr) => Some((f.clone(), region_span(app, *rr).map(|x| (x.1, x.2)))),
            _ => None,
        };
        if let Some((f, seg)) = item {
            crate::browser::start_file_drag(app, f, seg);
        }
    }
    // files dropped from the desktop onto the pane
    let dropped: Vec<PathBuf> = ui.ctx().input(|i| if i.pointer.hover_pos().is_some_and(|p| area.contains(p)) { i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| crate::soundlib::is_audio(p)).collect() } else { Vec::new() });
    if !dropped.is_empty() {
        crate::share::took_drop();
        add_files(app, dropped);
    }
    dialogs(app, ui.ctx());
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Heading(String),
    File(PathBuf, Vec<RegionRef>),
    Region(PathBuf, RegionRef),
}

fn select_row(app: &mut App, row: &Row, shift: bool, cmd: bool) {
    match row {
        Row::File(f, _) => {
            app.pa.sel_region = None;
            if shift || cmd {
                if !app.pa.selected.remove(f) {
                    app.pa.selected.insert(f.clone());
                }
            } else {
                app.pa.selected = [f.clone()].into();
            }
        }
        Row::Region(f, r) => {
            app.pa.selected = [f.clone()].into();
            app.pa.sel_region = Some(*r);
        }
        Row::Heading(_) => {}
    }
}

/// The Preview key command: plays or stops the selected file or region.
pub fn preview_selected(app: &mut App) -> bool {
    let Some((id, path, seg)) = selection_id(app) else { return false };
    let (vol, cyc) = (crate::afepreview::routed_gain(app, &path, app.pa.volume), app.pa.cycle);
    crate::preview::toggle(app, &id, &path, vol, seg, cyc);
    true
}

/// What Play plays: the selected region (its part of the file) or file.
fn selection_id(app: &App) -> Option<(String, PathBuf, Option<(f64, f64)>)> {
    let f = app.pa.selected.iter().next()?.clone();
    if let Some(r) = app.pa.sel_region {
        let (_, s, l) = region_span(app, r)?;
        return Some((format!("{}#{s:.3}", f.display()), f, Some((s, l))));
    }
    Some((f.display().to_string(), f, None))
}

pub fn reveal(f: &Path) {
    if let Some(dir) = f.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).stdin(std::process::Stdio::null()).spawn();
    }
}

/// The local menus: Edit, View, Audio File.
fn local_menus(app: &mut App, ui: &mut egui::Ui) {
    let mut run: Option<&str> = None;
    ui.menu_button_fit("Edit", |ui| {
        ui.set_min_width(220.0);
        for (c, k) in [("Undo", "Ctrl+Z"), ("Redo", "Ctrl+Shift+Z")] {
            if ui.add(egui::Button::new(c).shortcut_text(k)).clicked() {
                run = Some(c);
                ui.close();
            }
        }
        ui.separator();
        for (c, k) in [("Delete Files", "Ctrl+Backspace"), ("Select Used", ""), ("Select Unused", "Shift+U")] {
            if ui.add(egui::Button::new(c).shortcut_text(k)).clicked() {
                run = Some(c);
                ui.close();
            }
        }
        if ui.add(egui::Button::new("Select All").shortcut_text("Ctrl+A")).clicked() {
            app.pa.selected = files(app).into_iter().map(|f| f.0).collect();
            ui.close();
        }
        ui.separator();
        for (c, k) in [("Rename…", "Shift+Enter"), ("Create Group…", "Ctrl+G"), ("Delete Selected Audio File Groups", "")] {
            if ui.add(egui::Button::new(c).shortcut_text(k)).clicked() {
                run = Some(c);
                ui.close();
            }
        }
    });
    ui.menu_button_fit("View", |ui| {
        ui.set_min_width(220.0);
        let d = app.pa.details;
        if ui.add(egui::Button::selectable(d, "Show File Info")).clicked() {
            run = Some(if d { "Hide Audio File Details" } else { "Show Audio File Details" });
            ui.close();
        }
        ui.separator();
        for (c, k) in [("Show All Regions", "Alt+↓"), ("Hide All Regions", "Alt+↑")] {
            if ui.add(egui::Button::new(c).shortcut_text(k)).clicked() {
                run = Some(c);
                ui.close();
            }
        }
        ui.separator();
        if ui.button("Delete Selected Groups").clicked() {
            run = Some("Delete Selected Groups");
            ui.close();
        }
        ui.menu_button_fit("Group Files By", |ui| {
            for (g, n) in [(Group::None, "None"), (Group::Location, "Location"), (Group::Attributes, "File Attributes"), (Group::Selection, "Selection")] {
                if ui.add(egui::Button::selectable(app.pa.group == g, n)).clicked() {
                    app.pa.group = g;
                    ui.close();
                }
            }
        });
        ui.menu_button_fit("Sort Files By", |ui| {
            for (s, n) in [(Sort::None, "None"), (Sort::Name, "Name"), (Sort::Size, "Size"), (Sort::Drive, "Drive"), (Sort::BitDepth, "Bit Depth"), (Sort::FileType, "File Type"), (Sort::Length, "Length")] {
                if ui.add(egui::Button::selectable(app.pa.sort == s, n)).clicked() {
                    app.pa.sort = s;
                    ui.close();
                }
            }
        });
    });
    ui.menu_button_fit("Audio File", |ui| {
        ui.set_min_width(240.0);
        for (c, k) in [("Add Audio File…", "Ctrl+F"), ("Add Region", "Ctrl+R"), ("", ""), ("Delete Files", "Ctrl+Backspace"), ("Optimize Files…", "Ctrl+O"), ("Backup Files", "Ctrl+B"), ("Copy/Convert Files…", "Ctrl+K"), ("Move Files out of Project", ""), ("", ""), ("Import Region Information", "Ctrl+I"), ("Export Region Information", "Ctrl+E"), ("Save Region(s) As…", "")] {
            if c.is_empty() {
                ui.separator();
                continue;
            }
            if ui.add(egui::Button::new(file_wording(c, app.pa.selected.len())).shortcut_text(k)).clicked() {
                run = Some(c);
                ui.close();
            }
        }
        ui.separator();
        if ui.button("Show File in Finder").clicked() {
            if let Some(f) = app.pa.selected.iter().next() {
                reveal(f);
            }
            ui.close();
        }
    });
    if let Some(c) = run {
        match c {
            "Undo" => app.undo(),
            "Redo" => app.redo(),
            _ => {
                command(app, c);
            }
        }
    }
}

/// The sheets: rename, a group's name, Delete Files, Copy/Convert.
fn dialogs(app: &mut App, ctx: &egui::Context) {
    if let Some((what, mut text)) = app.pa.rename.take() {
        let mut done = None;
        let mut keep = true;
        egui::Window::new("Rename").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            let te = ui.text_edit_singleline(&mut text);
            crate::widgets::focus_once(ui, &te);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
                if ui.button("OK").clicked() || (te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                    done = Some(text.clone());
                }
            });
        });
        if let Some(n) = done {
            rename_done(app, what, n);
        } else if keep {
            app.pa.rename = Some((what, text));
        }
    }
    if let Some(mut name) = app.pa.group_name.take() {
        let mut keep = true;
        let mut ok = false;
        egui::Window::new("Create Group").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            let te = ui.text_edit_singleline(&mut name);
            crate::widgets::focus_once(ui, &te);
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
                ok = ui.button("OK").clicked() || (te.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            });
        });
        if ok {
            let sel = app.pa.selected.clone();
            for g in app.pa.groups.iter_mut() {
                g.1.retain(|f| !sel.contains(f));
            }
            app.pa.groups.push((name, sel));
            app.pa.group = Group::Selection;
        } else if keep {
            app.pa.group_name = Some(name);
        }
    }
    if app.pa.confirm_delete {
        let n = app.pa.selected.len();
        egui::Window::new("Delete Files").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            ui.label(format!("Delete {n} file{} from the project? Their regions are removed too.", if n == 1 { "" } else { "s" }));
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    app.pa.confirm_delete = false;
                }
                if ui.button("Remove from Project").clicked() {
                    app.pa.confirm_delete = false;
                    delete_files(app, false);
                }
                if ui.button("Move to Trash").clicked() {
                    app.pa.confirm_delete = false;
                    delete_files(app, true);
                }
            });
        });
    }
    if let Some(mut ms) = app.pa.optimize_ms.take() {
        let mut keep = true;
        let mut go = false;
        egui::Window::new("Optimize Files").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            ui.label("Removes the parts of the files no region uses. This can't be undone.");
            ui.add(egui::Slider::new(&mut ms, 0.0..=10_000.0).text("Additional Preservation (ms)"));
            ui.horizontal(|ui| {
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
                go = ui.button("OK").clicked();
            });
        });
        if go {
            optimize(app, ms);
        } else if keep {
            app.pa.optimize_ms = Some(ms);
        }
    }
    if let Some(mut c) = app.pa.convert.take() {
        let mut keep = true;
        let mut go = false;
        egui::Window::new("Copy/Convert Files").collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
            egui::ComboBox::from_label("Sample Rate").selected_text(format!("{} Hz", c.rate)).show_ui(ui, |ui| {
                for r in [44_100u32, 48_000, 88_200, 96_000, 176_400, 192_000] {
                    ui.selectable_value(&mut c.rate, r, format!("{r} Hz"));
                }
            });
            egui::ComboBox::from_label("Bit Depth").selected_text(format!("{} Bit", c.bits)).show_ui(ui, |ui| {
                for b in [16u16, 24, 32] {
                    ui.selectable_value(&mut c.bits, b, format!("{b} Bit"));
                }
            });
            egui::ComboBox::from_label("File Format").selected_text(c.format.name()).show_ui(ui, |ui| {
                for ft in crate::share::FileType::ALL {
                    ui.selectable_value(&mut c.format, ft, ft.name());
                }
            });
            egui::ComboBox::from_label("Stereo Conversion").selected_text(StereoConv::ALL.iter().find(|x| x.0 == c.stereo).map_or("", |x| x.1)).show_ui(ui, |ui| {
                for (v, n) in StereoConv::ALL {
                    ui.selectable_value(&mut c.stereo, v, n);
                }
            });
            ui.add_enabled_ui(c.bits < 32, |ui| {
                egui::ComboBox::from_label("Dither Type").selected_text(c.dither.name()).show_ui(ui, |ui| {
                    for d in crate::share::Dither::ALL {
                        ui.selectable_value(&mut c.dither, d, d.name());
                    }
                });
            });
            // (one file: a new name for the copy)
            if app.pa.selected.len() == 1 {
                ui.horizontal(|ui| {
                    ui.label("Name:");
                    ui.text_edit_singleline(&mut c.name);
                });
            }
            ui.checkbox(&mut c.move_refs, "Change file references in regions");
            ui.label(format!("Copy to: {}", c.dest.display()));
            ui.horizontal(|ui| {
                // (New Folder: a folder inside the destination, which becomes the destination)
                if ui.button("New Folder").clicked() {
                    if let Ok(f) = crate::share::new_folder_in(&c.dest) {
                        c.dest = f;
                    }
                }
                if ui.button("Choose Folder…").clicked() && !app.automated {
                    if let Some(d) = kn_ui::files::FileDialog::new().set_title("Copy/Convert Files to").set_directory(&c.dest).pick_folder() {
                        c.dest = d;
                    }
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
                go = ui.button("Convert").clicked();
            });
        });
        if go {
            convert(app, c);
        } else if keep {
            app.pa.convert = Some(c);
        }
    }
}

/// Window ▸ Open Project Audio (⌘8).
pub fn window(app: &mut App, ctx: &egui::Context) {
    if !app.pa.window {
        return;
    }
    let mut open = true;
    egui::Window::new("Project Audio").open(&mut open).default_size(vec2(620.0, 420.0)).resizable(true).show(ctx, |ui| {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width().max(420.0), ui.available_height().max(300.0)), Sense::hover());
        show(app, ui, r);
    });
    if !open {
        app.pa.window = false;
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn region_names_and_attribute_groups() {
        assert_eq!(next_region_name("Organ", 0), "Organ");
        assert_eq!(next_region_name("Organ", 1), "Organ.1");
        assert_eq!(next_region_name("Organ", 2), "Organ.2");
        assert_eq!(attributes_name(16, 1, "AIFF"), "16 bit Mono AIFF");
        assert_eq!(attributes_name(24, 2, "wav"), "24 bit Stereo WAVE");
        assert_eq!(slice_frames(1000, 0.5, 0.25, 2000), (500, 750));
        assert_eq!(slice_frames(1000, 1.9, 1.0, 2000), (1900, 2000));
    }

    use super::*;

    #[test]
    fn delete_files_trash_waits_for_close() {
        let pending = vec![PathBuf::from("/a/x.wav"), PathBuf::from("/a/y.wav")];
        let used: BTreeSet<PathBuf> = [PathBuf::from("/a/y.wav")].into_iter().collect();
        // (y's regions came back with Undo: it stays)
        assert_eq!(due_for_trash(&pending, &used), vec![PathBuf::from("/a/x.wav")]);
        let mut app = crate::tm::test_app();
        app.pa.selected = vec![PathBuf::from("/nonexistent/z.wav")].into_iter().collect();
        delete_files(&mut app, true);
        assert_eq!(app.pa.trash_on_close, vec![PathBuf::from("/nonexistent/z.wav")]);
        project_closed(&mut app);
        assert!(app.pa.trash_on_close.is_empty());
        assert_eq!(file_wording("Move Files out of Project", 1), "Move File out of Project");
        assert_eq!(file_wording("Move Files out of Project", 3), "Move Files out of Project");
        assert_eq!(file_wording("Copy/Convert Files…", 1), "Copy/Convert File…");
        assert_eq!(file_wording("Add Region", 1), "Add Region");
        let mut a = crate::tm::test_app();
        let f = PathBuf::from("/x/moved.wav");
        assert!(!uses_file(&a, &f));
        a.pa.added.push(f.clone());
        assert!(uses_file(&a, &f));
        let a = deinterleaved(&[0.1, 0.2, 0.3, 0.4], 48_000);
        assert_eq!(a.channels, vec![vec![0.1, 0.3], vec![0.2, 0.4]]);
    }

    #[test]
    fn wav_header_and_writer() {
        let dir = std::env::temp_dir().join(format!("lg-pa-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("t.wav");
        let one = vec![0.25f32; 4410];
        write_wav(&p, &[one.clone(), one], 44_100, 22_050, 24).unwrap();
        let i = file_info(&p).unwrap();
        assert_eq!((i.rate, i.bits, i.channels), (22_050, 24, 2));
        assert!((i.seconds - 0.1).abs() < 0.001, "{}", i.seconds);
        assert!(i.text().contains("22050 Hz") && i.text().contains("Stereo"));
        let a = lg_synth::wav::read_audio(&p).unwrap();
        assert_eq!(a.frames(), 2205);
        assert!((a.channels[0][100] - 0.25).abs() < 0.001);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn convert_helpers() {
        let ch = vec![vec![1.0f32, 0.5], vec![0.0, 0.5]];
        assert_eq!(stereo_convert(&ch, StereoConv::Keep).len(), 1);
        let m = stereo_convert(&ch, StereoConv::Mono);
        assert_eq!(m.len(), 1);
        assert_eq!(m[0].1, vec![vec![0.5, 0.5]]);
        let sp = stereo_convert(&ch, StereoConv::Split);
        assert_eq!(sp.iter().map(|x| x.0).collect::<Vec<_>>(), [".L", ".R"]);
        assert_eq!(sp[1].1[0], vec![0.0, 0.5]);
        assert!(is_compressed(Path::new("/a/B.MP3")) && is_compressed(Path::new("x.flac")) && !is_compressed(Path::new("x.wav")));
        assert!((hold_start(150.0, 100.0, 200.0, 10.0) - 2.5).abs() < 1e-9);
        assert_eq!(hold_start(50.0, 100.0, 200.0, 10.0), 0.0);
    }

    #[test]
    fn sizes() {
        assert_eq!(size_text(2048), "2 KB");
        assert_eq!(size_text(3 << 20), "3.0 MB");
    }
}
