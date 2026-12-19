#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]
mod model;
mod player;
mod preview;

use eframe::egui::{self, Color32, RichText};
use model::{Event, Opts, Step};
use player::Player;
use preview::{Kind, Preview, Ready, Slot};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use voiceclean_core::{analyze, io, process, Audio, Report, Stage};

// A few messages per file, so their size does not matter.
#[allow(clippy::large_enum_variant)]
enum Msg {
    Loaded(Result<Loaded, String>),
    Progress(String, f32),
    Processed(Result<Cleaned, String>),
    PickedOpen(PathBuf),
    PickedSave(PathBuf),
    PickedBed(PathBuf),
    Bed(Result<(PathBuf, Audio), String>),
    Saved(Result<PathBuf, String>),
    Excerpt(Result<Excerpted, String>),
    /// With the recording that was searched.
    Clicks(Result<(Arc<Audio>, model::Found), String>),
}

struct Excerpted {
    /// The recording it came from, which may have been replaced since.
    of: Arc<Audio>,
    stage: Stage,
    key: String,
    ready: Ready,
}

struct Loaded {
    path: PathBuf,
    audio: Arc<Audio>,
    format: io::Format,
    report: Report,
    picture: egui::ColorImage,
}

struct Cleaned {
    audio: Arc<Audio>,
    notes: Vec<String>,
    picture: egui::ColorImage,
    /// Loudness of the original and the cleaned audio, for the match toggle.
    loudness: (Option<f64>, Option<f64>),
}

#[derive(PartialEq)]
enum Busy {
    No,
    Loading,
    Processing(String, f32),
    Saving,
}

struct App {
    step: Step,
    busy: Busy,
    error: Option<String>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    input: Option<Loaded>,
    opts: Opts,
    cleaned: Option<Cleaned>,
    player: Option<Player>,
    cleaned_on: bool,
    match_loudness: bool,
    saved: Option<PathBuf>,
    /// Spectrograms of the original and the cleaned audio.
    textures: Option<[egui::TextureHandle; 2]>,
    pv: Preview,
    beds: u32,
    reading_bed: bool,
    bed_error: Option<String>,
    boost: bool,
    /// Why previews cannot play, if so.
    sound: Option<String>,
    /// Clicks, mouth sounds and thumps.
    ticks: model::Found,
}

impl App {
    fn new(arg: Option<PathBuf>, ctx: &egui::Context) -> App {
        let (tx, rx) = channel();
        let mut app = App {
            step: Step::Open,
            busy: Busy::No,
            error: None,
            tx,
            rx,
            input: None,
            opts: Opts::default(),
            cleaned: None,
            player: None,
            cleaned_on: true,
            match_loudness: true,
            saved: None,
            textures: None,
            pv: Preview::default(),
            beds: 0,
            reading_bed: false,
            bed_error: None,
            boost: true,
            sound: None,
            ticks: model::Found::in_report(&Report::default()),
        };
        if let Some(p) = arg {
            app.load(p, ctx);
        }
        app
    }

    /// Runs `job` on a worker thread. A panic becomes an error message.
    fn spawn<T: Send + 'static>(&self, ctx: &egui::Context, job: impl FnOnce() -> T + Send + 'static, wrap: fn(Result<T, String>) -> Msg) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job)).map_err(|_| "internal error while processing".to_string());
            let _ = tx.send(wrap(r));
            ctx.request_repaint();
        });
    }

    fn load(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.error = None;
        self.busy = Busy::Loading;
        self.spawn(
            ctx,
            move || {
                let (audio, format) = io::read_with_format(&path)?;
                let report = analyze(&audio, Default::default());
                let picture = model::spectrogram(&audio);
                Ok(Loaded { path, audio: Arc::new(audio), format, report, picture })
            },
            |r| Msg::Loaded(r.and_then(|r| r)),
        );
    }

    fn press(&mut self, slot: Slot, ctx: &egui::Context) {
        let Some(input) = &self.input else { return };
        // A preview being prepared for this stage also serves its other buttons.
        let preparing = self.pv.pending.clone();
        if !self.pv.press(slot) {
            return;
        }
        let stage = slot.stage;
        if slot.kind == Kind::Found && stage != Stage::Denoise {
            let (regions, context) = match stage {
                Stage::Declick => (&self.ticks.clicks, 0.15),
                Stage::Demouth => (&self.ticks.mouth, 0.15),
                Stage::Deplosive => (&input.report.plosives, 0.15),
                Stage::Deess => (&input.report.esses, 0.1),
                _ => (&self.ticks.thumps, 0.15),
            };
            let found = voiceclean_core::preview::found(&input.audio, regions, context);
            return self.pv.play_found(stage, Arc::new(found), self.boost, false);
        }
        let key = model::stage_key(stage, &self.opts);
        if let Some(r) = self.pv.cached(stage, &key) {
            return self.play_ready(stage, slot.kind, &r);
        }
        let running = preparing.is_some_and(|p| (p.0, &p.1) == (stage, &key));
        self.pv.pending = Some((stage, key.clone(), slot.kind));
        if running {
            return;
        }
        let (audio, start, settings) = (input.audio.clone(), self.opts.start_s, self.opts.settings_for(stage));
        let gain = voiceclean_core::working_gain(input.report.loudness);
        let added = stage == Stage::Music && self.opts.bed.is_some();
        self.spawn(
            ctx,
            move || {
                let e = voiceclean_core::preview::excerpt(&audio, gain, start, stage, &settings)?;
                Ok(Excerpted { of: audio, stage, key, ready: Ready::new(e, added) })
            },
            |r| Msg::Excerpt(r.and_then(|r| r)),
        );
    }

    fn play_ready(&mut self, stage: Stage, kind: Kind, r: &Arc<Ready>) {
        match (kind, &r.pauses) {
            (Kind::Found, Some(p)) => self.pv.play_found(stage, p.audio.clone(), self.boost, true),
            (Kind::Found, None) => {}
            _ => self.pv.play(stage, kind, r, self.boost),
        }
    }

    /// After a slider is released, recount with its new value.
    fn recount_clicks(&mut self, ctx: &egui::Context) {
        let Some(input) = &self.input else { return };
        if self.ticks.fits(&self.opts) {
            return;
        }
        let whole = model::Found::in_report(&input.report);
        if whole.fits(&self.opts) {
            self.ticks = whole;
            return;
        }
        let (audio, loudness, start, sens) = (input.audio.clone(), input.report.loudness, self.opts.start_s, self.opts.sensitivity());
        self.spawn(ctx, move || { let found = model::find_ticks(&audio, loudness, start, sens); Ok((audio, found)) }, |r| Msg::Clicks(r.and_then(|r| r)));
    }

    fn load_bed(&mut self, path: PathBuf, ctx: &egui::Context) {
        self.reading_bed = true;
        self.bed_error = None;
        self.spawn(ctx, move || Ok((path.clone(), io::read(&path)?)), |r| Msg::Bed(r.and_then(|r| r)));
    }

    fn start_processing(&mut self, ctx: &egui::Context) {
        self.pv.stop();
        let Some(input) = &self.input else { return };
        let (audio, settings, tx, c) = (input.audio.clone(), self.opts.settings(), self.tx.clone(), ctx.clone());
        self.error = None;
        self.busy = Busy::Processing("Starting".into(), 0.0);
        self.spawn(
            ctx,
            move || {
                let mut last = Instant::now();
                let (out, notes) = process(&audio, &settings, &mut |stage, f| {
                    if last.elapsed() > Duration::from_millis(40) || f >= 1.0 {
                        last = Instant::now();
                        let _ = tx.send(Msg::Progress(stage.to_string(), f));
                        c.request_repaint();
                    }
                })?;
                let loudness = (model::heard_loudness(&audio), model::heard_loudness(&out));
                let picture = model::spectrogram(&out);
                Ok(Cleaned { audio: Arc::new(out), notes, picture, loudness })
            },
            |r| Msg::Processed(r.and_then(|r| r)),
        );
    }

    fn pump(&mut self, ctx: &egui::Context) {
        while let Ok(m) = self.rx.try_recv() {
            match m {
                Msg::Loaded(Ok(l)) => {
                    // The music was chosen on the first page, for whichever recording follows.
                    self.opts = Opts { bed: self.opts.bed.take(), music: self.opts.music, ..Opts::for_report(&l.report) };
                    self.pv = Preview::default();
                    // Debug builds only: lets automated runs add a music file without the native dialog.
                    #[cfg(debug_assertions)]
                    if let Some(p) = std::env::var_os("VOICECLEAN_TEST_MUSIC") {
                        self.load_bed(PathBuf::from(p), ctx);
                    }
                    self.ticks = model::Found::in_report(&l.report);
                    self.sound = player::probe();
                    self.input = Some(l);
                    self.busy = Busy::No;
                }
                Msg::Loaded(Err(e)) | Msg::Processed(Err(e)) | Msg::Saved(Err(e)) => {
                    self.error = Some(e);
                    self.busy = Busy::No;
                }
                Msg::Progress(s, f) => {
                    if matches!(self.busy, Busy::Processing(..)) {
                        self.busy = Busy::Processing(s, f)
                    }
                }
                Msg::Processed(Ok(c)) => {
                    if let Some(i) = &self.input {
                        self.player = Some(Player::new(vec![i.audio.clone(), c.audio.clone()]));
                    }
                    self.cleaned = Some(c);
                    self.saved = None;
                    self.cleaned_on = true;
                    self.textures = None;
                    self.busy = Busy::No;
                    self.apply_gains();
                    self.step = self.step.after(Event::Processed);
                }
                Msg::Excerpt(Ok(e)) => {
                    if !self.is_open(&e.of) {
                        continue;
                    }
                    let (st, key, r) = (e.stage, e.key, Arc::new(e.ready));
                    let current = key == model::stage_key(st, &self.opts);
                    if current {
                        self.pv.store(st, key.clone(), r.clone());
                    }
                    if let Some((_, _, kind)) = self.pv.pending.clone().filter(|p| (p.0, &p.1) == (st, &key)) {
                        self.pv.pending = None;
                        if current {
                            self.play_ready(st, kind, &r);
                        }
                    }
                }
                Msg::Excerpt(Err(e)) => {
                    self.pv.pending = None;
                    self.error = Some(e);
                }
                Msg::Clicks(Ok((of, found))) => {
                    if self.is_open(&of) && found.fits(&self.opts) {
                        self.ticks = found;
                    }
                }
                Msg::Clicks(Err(e)) => self.error = Some(e),
                // The dialogs do not block the window, so the user may have moved on.
                Msg::PickedOpen(p) => {
                    if self.step == Step::Open && self.busy == Busy::No {
                        self.load(p, ctx)
                    }
                }
                Msg::PickedSave(p) => {
                    if self.step == Step::Export && self.busy == Busy::No {
                        self.save(p, ctx)
                    }
                }
                Msg::PickedBed(p) => self.load_bed(p, ctx),
                Msg::Bed(r) => {
                    self.reading_bed = false;
                    match r {
                        Ok((path, a)) => {
                            self.beds += 1;
                            self.opts.bed = Some(model::Bed { path, audio: Arc::new(a), id: self.beds });
                            self.opts.music = true;
                            self.bed_error = None;
                        }
                        Err(e) => self.bed_error = Some(e),
                    }
                }
                Msg::Saved(Ok(p)) => {
                    self.saved = Some(p);
                    self.busy = Busy::No;
                }
            }
        }
    }

    fn is_open(&self, a: &Arc<Audio>) -> bool {
        self.input.as_ref().is_some_and(|i| Arc::ptr_eq(&i.audio, a))
    }

    fn apply_gains(&self) {
        if let (Some(p), Some(c)) = (&self.player, &self.cleaned) {
            let (a, b) = if self.match_loudness { model::match_gains(c.loudness.0, c.loudness.1) } else { (1.0, 1.0) };
            p.set_gain(0, a);
            p.set_gain(1, b);
        }
    }

    fn save(&mut self, mut path: PathBuf, ctx: &egui::Context) {
        let (Some(input), Some(c)) = (&self.input, &self.cleaned) else { return };
        if path.extension().is_none() {
            path.set_extension(&input.format.ext);
        }
        let (audio, format) = (c.audio.clone(), input.format.for_path(&path));
        self.busy = Busy::Saving;
        self.saved = None;
        self.error = None;
        self.spawn(ctx, move || io::write(&path, &audio, &format?).map(|_| path), |r| Msg::Saved(r.and_then(|r| r)));
    }

    fn go(&mut self, e: Event) {
        self.pv.stop();
        if e == Event::Another || (e == Event::Back && self.step == Step::Compare) {
            self.player = None;
        }
        if let Some(p) = &self.player {
            p.pause();
        }
        self.step = self.step.after(e);
        if e == Event::Another {
            self.input = None;
            self.cleaned = None;
            self.saved = None;
            self.error = None;
        }
    }

    /// File dialogs block, so they run on a thread. macOS only allows them on the main thread.
    fn pick(&self, ctx: &egui::Context, what: Pick) {
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        let dir = self.input.as_ref().and_then(|i| i.path.parent().map(|p| p.to_path_buf()));
        let name = self.input.as_ref().map(|i| model::clean_name(&i.path)).unwrap_or_default();
        let job = move || {
            let mut d = rfd::FileDialog::new();
            if let Some(dir) = dir {
                d = d.set_directory(dir);
            }
            let picked = match what {
                Pick::Save => d.add_filter("Audio", io::EXTENSIONS).set_file_name(name).save_file().map(Msg::PickedSave),
                Pick::Open => d.add_filter("Audio", io::EXTENSIONS).pick_file().map(Msg::PickedOpen),
                Pick::Bed => d.add_filter("Audio", io::EXTENSIONS).pick_file().map(Msg::PickedBed),
            };
            if let Some(m) = picked {
                let _ = tx.send(m);
                ctx.request_repaint();
            }
        };
        if cfg!(target_os = "macos") {
            job()
        } else {
            std::thread::spawn(job);
        }
    }
}

#[derive(Clone, Copy)]
enum Pick {
    Open,
    Save,
    Bed,
}

/// Preview buttons of one stage. A stage can be previewed while its toggle is off.
#[allow(clippy::too_many_arguments)]
fn preview_row(ui: &mut egui::Ui, pv: &Preview, st: Stage, key: &str, found: Option<(&str, Option<usize>)>, off: bool, added: bool, press: &mut Vec<Slot>) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 4.0;
        ui.add_enabled_ui(!off, |ui| {
            let kinds: &[(Kind, &str)] = if matches!(st, Stage::Compress | Stage::Room | Stage::Loudness) {
                &[(Kind::Before, "Play before"), (Kind::After, "Play after")]
            } else {
                &[(Kind::Before, "Play before"), (Kind::After, "Play after"), (Kind::Removed, if added { "Play music" } else { "Play removed" })]
            };
            for &(kind, label) in kinds {
                let slot = Slot { stage: st, kind };
                if ui.add(egui::Button::new(label).small().selected(pv.active == Some(slot))).clicked() {
                    press.push(slot);
                }
            }
            if let Some((name, n)) = found {
                let slot = Slot { stage: st, kind: Kind::Found };
                let label = n.map_or(format!("Play {name}"), |n| format!("Play {name} ({n})"));
                let b = egui::Button::new(label).small().selected(pv.active == Some(slot));
                if ui.add_enabled(n != Some(0), b).clicked() {
                    press.push(slot);
                }
            }
        });
        if pv.pending.as_ref().is_some_and(|p| p.0 == st) {
            ui.add(egui::Spinner::new().size(14.0));
            ui.weak("Preparing...");
        } else if let Some(r) = pv.cached(st, key) {
            if let Some(p) = &r.pauses {
                ui.weak(format!("{} pauses, {:.1} s", p.count, p.seconds));
                if !p.used {
                    ui.weak("No clean pause here. Noise is read from the quietest moments at each frequency.");
                }
            }
        }
        if pv.active.is_some_and(|a| a.stage == st) && pv.applied_db >= 0.5 {
            ui.weak(format!("+{:.0} dB", pv.applied_db));
        }
    });
}

/// A slider with a notch at the value read from the recording, which the handle
/// catches on. Returns whether the user moved it.
#[allow(clippy::too_many_arguments)]
fn notch_slider(ui: &mut egui::Ui, v: &mut f32, range: std::ops::RangeInclusive<f32>, at: f32, how: &str, unit: &str, decimals: usize, text: &str) -> bool {
    let r = ui.add(egui::Slider::new(v, range.clone()).suffix(unit).fixed_decimals(decimals).text(text));
    if r.dragged() && (*v - at).abs() < 0.015 * (range.end() - range.start()) {
        *v = at;
    }
    // The handle's centre travels between these two.
    let radius = ui.spacing().interact_size.y.min(r.rect.height()) / 2.5;
    let rail = r.rect.left() + radius..=r.rect.left() + ui.spacing().slider_width - radius;
    let x = egui::remap_clamp(at, range, rail);
    let (notch, _) = ui.allocate_exact_size(egui::vec2(ui.spacing().slider_width, 14.0), egui::Sense::hover());
    let colour = ui.visuals().weak_text_color();
    ui.painter().line_segment([egui::pos2(x, r.rect.bottom() - 3.0), egui::pos2(x, notch.top() + 2.0)], (2.0, colour));
    ui.painter().text(egui::pos2(x + 5.0, notch.center().y), egui::Align2::LEFT_CENTER, format!("{how} {at:.decimals$}{unit}"), egui::FontId::proportional(11.0), colour);
    r.changed()
}

fn error_label(ui: &mut egui::Ui, error: &Option<String>) {
    if let Some(e) = error {
        ui.colored_label(Color32::from_rgb(230, 90, 80), format!("Error: {e}"));
    }
}

/// Whether a slider came to rest on a new value.
fn settled(r: &egui::Response) -> bool {
    r.drag_stopped() || (r.changed() && !r.dragged())
}

fn stage_header(ui: &mut egui::Ui, step: Step) {
    ui.horizontal(|ui| {
        for (i, (s, name)) in [(Step::Open, "Open"), (Step::Review, "Review"), (Step::Compare, "Compare"), (Step::Export, "Export")].into_iter().enumerate() {
            let t = RichText::new(format!("{}  {name}", i + 1));
            ui.label(if s == step { t.strong().size(16.0) } else { t.weak() });
            if i < 3 {
                ui.weak(">");
            }
        }
    });
    ui.separator();
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.pump(&ctx);
        if self.step == Step::Open && self.busy == Busy::No {
            if let Some(p) = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf())) {
                self.load(p, &ctx);
            }
        }
        egui::CentralPanel::default().frame(egui::Frame::central_panel(ui.style())).show(ui, |ui| {
            stage_header(ui, self.step);
            match self.step {
                Step::Open => self.open_ui(ui, &ctx),
                Step::Review => self.review_ui(ui, &ctx),
                Step::Compare => self.compare_ui(ui, &ctx),
                Step::Export => self.export_ui(ui, &ctx),
            }
        });
    }
}

impl App {
    fn error_ui(&self, ui: &mut egui::Ui) {
        error_label(ui, &self.error);
    }

    fn open_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let loading = self.busy == Busy::Loading;
        let mut next = false;
        let ready = self.input.is_some() && !loading && !self.reading_bed;
        egui::Panel::bottom("nav").show(ui, |ui| {
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Min), |ui| {
                next = ui.add_enabled(ready, egui::Button::new(RichText::new("Next").size(16.0))).clicked();
            });
        });
        ui.add_space(30.0);
        ui.vertical_centered(|ui| {
            if loading {
                ui.add(egui::Spinner::new().size(40.0));
                ui.label("Reading and analysing the recording. A long file takes a minute.");
            } else {
                ui.heading("Clean up a voice recording");
                match &self.input {
                    Some(i) => ui.label(format!(
                        "{} ({})",
                        i.path.file_name().unwrap_or_default().to_string_lossy(),
                        model::clock(i.audio.len(), i.audio.sample_rate)
                    )),
                    None => ui.label("Drop an audio file on this window, or choose one."),
                };
                ui.add_space(10.0);
                let label = if self.input.is_some() { "Choose another..." } else { "Choose file..." };
                if ui.add(egui::Button::new(RichText::new(label).size(18.0)).min_size(egui::vec2(180.0, 40.0))).clicked() {
                    self.pick(ctx, Pick::Open);
                }
                ui.weak("wav, flac, mp3, m4a, ogg, opus and more");
            }
            ui.add_space(10.0);
            self.error_ui(ui);
            ui.add_space(30.0);
            ui.strong("Background music (optional)");
            match &self.opts.bed {
                Some(b) => ui.label(format!("{} ({})", b.name(), model::clock(b.audio.len(), b.audio.sample_rate))),
                None => ui.weak("Mixed in under the cleaned voice."),
            };
            if self.reading_bed {
                ui.add(egui::Spinner::new().size(14.0));
            } else {
                let label = if self.opts.bed.is_some() { "Choose other music..." } else { "Choose music..." };
                if ui.button(label).clicked() {
                    self.pick(ctx, Pick::Bed);
                }
                if self.opts.bed.is_some() && ui.button("Remove music").clicked() {
                    self.opts.bed = None;
                    self.opts.music = false;
                }
            }
            error_label(ui, &self.bed_error);
        });
        if next {
            self.go(Event::Next);
        }
    }

    fn review_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        self.pv.tick();
        if self.pv.active.is_some() || self.pv.pending.is_some() {
            ctx.request_repaint_after(Duration::from_millis(100));
        }
        let Some(input) = &self.input else { return };
        let (f, r) = (model::findings(&input.report), &input.report);
        let name = input.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let busy = matches!(self.busy, Busy::Processing(..));
        let has_bed = self.opts.bed.is_some();
        let sr = input.audio.sample_rate;
        let keys: Vec<(Stage, String)> = Stage::ALL.iter().map(|&s| (s, model::stage_key(s, &self.opts))).collect();
        let pv = &self.pv;
        let (blocked, n_clicks, n_mouth, n_thumps) = (self.sound.is_some(), self.ticks.clicks.len(), self.ticks.mouth.len(), self.ticks.thumps.len());
        let near = self.ticks.near_s.is_some();
        let mut presses: Vec<Slot> = vec![];
        let (mut released, mut boost_changed) = (false, false);
        let mut row = |ui: &mut egui::Ui, st: Stage, found: Option<(&str, usize)>| {
            let key = keys.iter().find(|k| k.0 == st).map_or("", |k| k.1.as_str());
            // Pauses are known only once the noise excerpt has run.
            let found = if st == Stage::Denoise { Some(("pauses", pv.cached(st, key).and_then(|r| r.pauses.as_ref().map(|p| p.count)))) } else { found.map(|(n, c)| (n, Some(c))) };
            preview_row(ui, pv, st, key, found, blocked, st == Stage::Music, &mut presses)
        };
        let mut go = false;
        let mut back = false;

        egui::Panel::bottom("nav").show(ui, |ui| {
            ui.add_space(6.0);
            match &self.busy {
                Busy::Processing(stage, frac) => {
                    ui.add(egui::ProgressBar::new(*frac).text(stage.as_str()).animate(true));
                }
                _ => self.error_ui(ui),
            }
            ui.horizontal(|ui| {
                back = ui.add_enabled(!busy, egui::Button::new("Back")).clicked();
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    go = ui.add_enabled(!busy, egui::Button::new(RichText::new("Apply").size(16.0))).clicked();
                });
            });
        });
        let last = (input.audio.len() as f32 / sr as f32 - voiceclean_core::preview::EXCERPT_S as f32).max(0.0);
        let mut moved = false;
        egui::Panel::top("start").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("Preview 10 s from");
                ui.spacing_mut().slider_width = (ui.available_width() - 90.0).max(100.0);
                let slider = egui::Slider::new(&mut self.opts.start_s, 0.0..=last)
                    .step_by(0.1)
                    .custom_formatter(|s, _| model::minutes(s))
                    .custom_parser(model::seconds);
                let r = ui.add_enabled(last > 0.0 && !busy, slider);
                moved = r.changed();
                released |= settled(&r);
            });
            ui.add_space(4.0);
        });
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
            ui.spacing_mut().slider_width = 240.0;
            ui.add_enabled_ui(!busy, |ui| {
                ui.strong(name);
                ui.label(&f.level);
                match &self.sound {
                    Some(e) => {
                        ui.colored_label(Color32::from_rgb(230, 170, 60), format!("No sound: {}. The preview buttons are off.", e.trim_end_matches('.')));
                    }
                    None => boost_changed = ui.checkbox(&mut self.boost, "Boost quiet previews (removed signal and pauses)").changed(),
                }
                ui.weak("Before has the enabled stages above it applied. After adds this stage.");
                ui.add_space(4.0);
                let o = &mut self.opts;
                let (fit_denoise, fit_threshold) = (o.fitting_denoise_db(), o.fitting_threshold_db());
                for st in Stage::ALL {
                    match st {
                        Stage::Declip => {
                            stage(ui, &mut o.declip, "Repair clipped peaks", &f.clip, |ui| row(ui, Stage::Declip, None), |_| {});
                        }
                        Stage::Music => {
                            let title = if has_bed { "Background music" } else { "Background music (choose a file on the first page)" };
                            let text = o.bed.as_ref().map(|b| format!("{} ({})", b.name(), model::clock(b.audio.len(), b.audio.sample_rate))).unwrap_or_default();
                            ui.add_enabled_ui(has_bed, |ui| {
                                stage(ui, &mut o.music, title, &text, |ui| row(ui, Stage::Music, None), |ui| {
                                    ui.add(egui::Slider::new(&mut o.mix.level_db, -40.0..=12.0).suffix(" dB").text("gain (at 0 the music is as loud as the voice)"));
                                });
                            });
                        }
                        Stage::Duck => {
                            let mut on = o.is_on(Stage::Duck);
                            ui.add_enabled_ui(o.is_on(Stage::Music), |ui| {
                                let was = on;
                                stage(ui, &mut on, "Background music autoduck", "Turns the music down while someone speaks.", |ui| row(ui, Stage::Duck, None), |ui| {
                                    let m = &mut o.mix;
                                    ui.add(egui::Slider::new(&mut m.duck_db, 0.0..=30.0).suffix(" dB").text("strength"));
                                    ui.add(egui::Slider::new(&mut m.threshold_db, 10.0..=40.0).suffix(" dB").text("threshold, under the loud words"));
                                    ui.add(egui::Slider::new(&mut m.attack_ms, 20.0..=2000.0).suffix(" ms").text("fall ahead of speech"));
                                    ui.add(egui::Slider::new(&mut m.hold_ms, 0.0..=4000.0).suffix(" ms").text("stay down in pauses shorter than this"));
                                    ui.add(egui::Slider::new(&mut m.release_ms, 50.0..=5000.0).suffix(" ms").text("rise after speech"));
                                    ui.checkbox(&mut o.multiband, "Multiband");
                                    if o.multiband {
                                        ui.indent("multiband", |ui| {
                                            ui.add(egui::Slider::new(&mut m.carve_db, 0.0..=24.0).suffix(" dB").text("most extra, in the bands the voice uses"));
                                            ui.add(egui::Slider::new(&mut m.clearance_db, 0.0..=24.0).suffix(" dB").text("distance to keep under the voice"));
                                        });
                                    }
                                });
                                if on != was {
                                    o.autoduck = on;
                                }
                            });
                        }
                        Stage::Dethump => {
                            stage(ui, &mut o.dethump, "Soften thumps", &model::clicks_text(n_thumps, "hits on the desk or the stand", near), |ui| row(ui, Stage::Dethump, Some(("thumps", n_thumps))), |ui| {
                                released |= settled(&ui.add(egui::Slider::new(&mut o.thump_sens, 0.0..=1.0).text("sensitivity")));
                                ui.add(egui::Slider::new(&mut o.thump_strength, 0.0..=1.0).text("strength"));
                            });
                        }
                        Stage::Deplosive => {
                            stage(ui, &mut o.deplosive, "Soften plosives (p, b)", &f.plosives, |ui| row(ui, Stage::Deplosive, Some(("plosives", r.plosives.len()))), |ui| {
                                ui.add(egui::Slider::new(&mut o.plosive_strength, 0.0..=1.0).text("strength"));
                            });
                        }
                        Stage::Demouth => {
                            stage(ui, &mut o.demouth, "Soften mouth sounds and creaks", &model::clicks_text(n_mouth, "ticks", near), |ui| row(ui, Stage::Demouth, Some(("ticks", n_mouth))), |ui| {
                                released |= settled(&ui.add(egui::Slider::new(&mut o.mouth_sens, 0.0..=1.0).text("sensitivity")));
                                ui.add(egui::Slider::new(&mut o.mouth_strength, 0.0..=1.0).text("strength"));
                            });
                        }
                        Stage::Highpass => {
                            stage(ui, &mut o.highpass, "Cut rumble (high-pass)", "Removes low thumps, wind and handling noise below the cutoff.", |ui| row(ui, Stage::Highpass, None), |ui| {
                                ui.horizontal(|ui| {
                                    ui.add(egui::Slider::new(&mut o.highpass_hz, 40.0..=200.0).suffix(" Hz"));
                                    for s in [12, 24, 36, 48] {
                                        ui.selectable_value(&mut o.slope, s, format!("{s}"));
                                    }
                                    ui.weak("dB/octave");
                                });
                            });
                        }
                        Stage::Dehum => {
                            stage(ui, &mut o.dehum, "Remove mains hum", &f.hum, |ui| row(ui, Stage::Dehum, None), |_| {});
                        }
                        Stage::Declick => {
                            stage(ui, &mut o.declick, "Soften clicks", &model::clicks_text(n_clicks, "clicks", near), |ui| row(ui, Stage::Declick, Some(("clicks", n_clicks))), |ui| {
                                released |= settled(&ui.add(egui::Slider::new(&mut o.click_sens, 0.0..=1.0).text("sensitivity")));
                                ui.add(egui::Slider::new(&mut o.click_strength, 0.0..=1.0).text("strength, reaches further in quiet places"));
                            });
                        }
                        Stage::Deverb => {
                            stage(ui, &mut o.deverb, "Reduce reverb and echo", &f.reverb, |ui| row(ui, Stage::Deverb, None), |ui| {
                                ui.add(egui::Slider::new(&mut o.deverb_strength, 0.0..=1.0).text("strength"));
                                if let Some(t) = &mut o.t60 {
                                    let detected = model::detected_t60(r);
                                    let how = if r.reverb.is_known() { "measured" } else { "assumed" };
                                    notch_slider(ui, t, 0.1..=detected.max(1.5), detected, how, " s", 2, "reverb time");
                                    ui.weak("At 0.25 s or less the room counts as dry, and only echoes are removed.");
                                }
                            });
                        }
                        Stage::Denoise => {
                            stage(ui, &mut o.denoise, "Reduce background noise", &f.noise, |ui| row(ui, Stage::Denoise, None), |ui| {
                                match fit_denoise {
                                    Some(fit) => {
                                        notch_slider(ui, &mut o.denoise_db, 3.0..=30.0, fit, "estimated", " dB", 0, "strength");
                                    }
                                    None => {
                                        ui.add(egui::Slider::new(&mut o.denoise_db, 3.0..=30.0).suffix(" dB").text("strength"));
                                    }
                                }
                                ui.horizontal(|ui| {
                                    ui.weak("version");
                                    use voiceclean_core::DenoiseStyle::*;
                                    for (style, name) in [(Handrolled, "Handrolled"), (Audacity, "Audacity")] {
                                        ui.selectable_value(&mut o.denoise_style, style, name);
                                    }
                                });
                            });
                        }
                        Stage::Eq => {
                            stage(ui, &mut o.auto_eq, "Correct the tone (gentle EQ)", &f.eq, |ui| row(ui, Stage::Eq, None), |_| {});
                        }
                        Stage::Deess => {
                            stage(ui, &mut o.deess, "Soften harsh S sounds (de-esser)", "Turns down sharp sibilance.", |ui| row(ui, Stage::Deess, Some(("esses", r.esses.len()))), |ui| {
                                ui.add(egui::Slider::new(&mut o.deess_amount, 0.0..=1.0).text("amount"));
                            });
                        }
                        Stage::Expand => {
                            stage(ui, &mut o.expand, "Quieten the pauses (expander)", "Turns down what is left between words, before the compressor and the final loudness can lift it.", |ui| row(ui, Stage::Expand, None), |ui| {
                                let e = &mut o.expand_is;
                                ui.add(egui::Slider::new(&mut e.range_db, 2.0..=24.0).suffix(" dB").text("strength (most it turns down)"));
                                let text = "threshold, under the loud words";
                                match fit_threshold {
                                    Some(fit) => {
                                        if o.expand_fits {
                                            e.threshold_db = fit;
                                        }
                                        if notch_slider(ui, &mut e.threshold_db, 10.0..=40.0, fit, "estimated", " dB", 0, text) {
                                            o.expand_fits = e.threshold_db == fit;
                                        }
                                    }
                                    None => {
                                        ui.add(egui::Slider::new(&mut e.threshold_db, 10.0..=40.0).suffix(" dB").text(text));
                                    }
                                }
                                ui.collapsing("Shape", |ui| {
                                    ui.add(egui::Slider::new(&mut e.ratio, 1.2..=6.0).suffix(" : 1").text("ratio"));
                                    ui.add(egui::Slider::new(&mut e.open_ms, 5.0..=100.0).suffix(" ms").text("open ahead of a word"));
                                    ui.add(egui::Slider::new(&mut e.hold_ms, 0.0..=400.0).suffix(" ms").text("wait after a word"));
                                    ui.add(egui::Slider::new(&mut e.close_ms, 20.0..=1000.0).suffix(" ms").text("close"));
                                });
                            });
                        }
                        Stage::Room => {
                            stage(ui, &mut o.room, "Add a room (reverb)", "A short, quiet room in place of the recorded one. Covers small leftovers of the cleanup.", |ui| row(ui, Stage::Room, None), |ui| {
                                ui.horizontal(|ui| {
                                    use voiceclean_core::RoomKind::*;
                                    for (kind, name) in [(Booth, "Vocal booth"), (Studio, "Treated studio"), (Cozy, "Cozy room")] {
                                        if kind.is_available() {
                                            ui.selectable_value(&mut o.room_is.kind, kind, name);
                                        }
                                    }
                                });
                                ui.add(egui::Slider::new(&mut o.room_is.level_db, -35.0..=-8.0).suffix(" dB").text("from the voice"));
                            });
                        }
                        Stage::Compress => {
                            stage(ui, &mut o.compress, "Even out the volume (compressor)", "Brings loud and quiet words closer together.", |ui| row(ui, Stage::Compress, None), |ui| {
                                let c = &mut o.compress_is;
                                ui.add(egui::Slider::new(&mut c.ratio, 1.0..=8.0).suffix(" : 1").text("strength (ratio)"));
                                ui.collapsing("Shape", |ui| {
                                    ui.add(egui::Slider::new(&mut c.threshold_db, -6.0..=20.0).suffix(" dB").text("threshold, under the loud words"));
                                    ui.add(egui::Slider::new(&mut c.knee_db, 0.0..=18.0).suffix(" dB").text("knee"));
                                    ui.add(egui::Slider::new(&mut c.attack_ms, 1.0..=100.0).suffix(" ms").text("attack"));
                                    ui.add(egui::Slider::new(&mut c.release_ms, 30.0..=1000.0).suffix(" ms").text("release"));
                                });
                            });
                        }
                        Stage::Loudness => {
                            stage(ui, &mut o.loudness, "Set the final loudness", "The same level as the recording, or a fixed one. -16 LUFS is common for stereo speech. Mono files get 3 dB less.", |ui| row(ui, Stage::Loudness, None), |ui| {
                                ui.horizontal(|ui| {
                                    ui.selectable_value(&mut o.as_input, true, "Same as the recording");
                                    ui.selectable_value(&mut o.as_input, false, "Fixed");
                                    if !o.as_input {
                                        ui.add(egui::Slider::new(&mut o.lufs, -30.0..=-10.0).suffix(" LUFS"));
                                    }
                                });
                            });
                        }
                    }
                }
            });
        });
        if boost_changed {
            self.pv.set_boost(self.boost);
        }
        // A stage that was switched off has no button left to stop its sound.
        let sounding = self.pv.active.map(|a| a.stage).or(self.pv.pending.as_ref().map(|p| p.0));
        if sounding.is_some_and(|s| !self.opts.is_on(s)) {
            self.pv.stop();
        }
        if released {
            self.recount_clicks(ctx);
        }
        if moved {
            self.pv.stop();
        }
        for slot in presses {
            self.press(slot, ctx);
        }
        if back {
            self.go(Event::Back);
        }
        if go {
            self.start_processing(ctx);
        }
    }

    fn compare_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let (Some(input), Some(c)) = (&self.input, &self.cleaned) else { return };
        let mut ev = None;
        egui::Panel::bottom("nav").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button("Back").clicked() {
                    ev = Some(Event::Back);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new("Next").size(16.0))).clicked() {
                        ev = Some(Event::Export);
                    }
                });
            });
        });
        let (Some(player), len) = (&self.player, input.audio.len()) else { return };
        let mut gains = false;

        ui.horizontal(|ui| {
            let label = if player.playing() { "Pause" } else { "Play" };
            if ui.add_enabled(player.can_play(), egui::Button::new(RichText::new(label).size(16.0)).min_size(egui::vec2(80.0, 30.0))).clicked() {
                player.toggle();
            }
            if ui.selectable_label(!self.cleaned_on, "Original").clicked() {
                self.cleaned_on = false;
            }
            if ui.selectable_label(self.cleaned_on, "Cleaned").clicked() {
                self.cleaned_on = true;
            }
            gains = ui.checkbox(&mut self.match_loudness, "Match loudness").changed();
            let t = |samples| model::clock(samples, input.audio.sample_rate);
            ui.label(format!("{} / {}", t(player.shared.position() as usize), t(len)));
        });
        player.set_track(self.cleaned_on as usize);
        if let Some(e) = &player.error {
            ui.colored_label(Color32::from_rgb(230, 170, 60), format!("No sound: {e}. You can still look at the spectrograms and export."));
        }
        if ui.input(|i| i.key_pressed(egui::Key::Space)) {
            player.toggle();
        }

        let w = ui.available_width().max(100.0);
        let textures = self.textures.get_or_insert_with(|| {
            [("before", &input.picture), ("after", &c.picture)]
                .map(|(name, p)| ctx.load_texture(name, p.clone(), egui::TextureOptions::LINEAR))
        });
        let lane_h = ((ui.available_height() - 130.0) / 2.0).clamp(90.0, 240.0);
        let (rect, resp) = ui.allocate_exact_size(egui::vec2(w, lane_h * 2.0 + 6.0), egui::Sense::click_and_drag());
        let paint = ui.painter_at(rect);
        for (k, name) in ["Original", "Cleaned"].into_iter().enumerate() {
            let lane = egui::Rect::from_min_size(rect.min + egui::vec2(0.0, k as f32 * (lane_h + 6.0)), egui::vec2(w, lane_h));
            let active = (k == 1) == self.cleaned_on;
            let whole = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
            paint.image(textures[k].id(), lane, whole, if active { Color32::WHITE } else { Color32::from_gray(130) });
            for (hz, label) in [(100.0, "100"), (1000.0, "1k"), (10_000.0, "10k")] {
                if let Some(y) = model::frequency_y(hz, input.audio.sample_rate) {
                    let at = egui::pos2(lane.right() - 4.0, lane.top() + y * lane_h);
                    paint.text(at, egui::Align2::RIGHT_CENTER, label, egui::FontId::proportional(10.0), Color32::from_gray(200));
                }
            }
            paint.text(lane.min + egui::vec2(6.0, 3.0), egui::Align2::LEFT_TOP, name, egui::FontId::proportional(12.0), Color32::from_gray(180));
        }
        if let (true, Some(p)) = (resp.clicked() || resp.dragged(), resp.interact_pointer_pos()) {
            player.seek(model::frame_at(p.x, rect.left(), rect.width(), len));
        }
        let x = rect.left() + (player.shared.position() / len as f64) as f32 * rect.width();
        paint.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], (2.0, Color32::from_rgb(255, 200, 60)));
        ui.weak("Click or drag a spectrogram to jump. Space plays and pauses.");

        ui.add_space(6.0);
        ui.strong("What was done");
        egui::ScrollArea::vertical().show(ui, |ui| {
            c.notes.iter().for_each(|n| {
                ui.label(format!("- {n}"));
            });
        });
        if player.playing() {
            ctx.request_repaint();
        }
        if gains {
            self.apply_gains();
        }
        if let Some(e) = ev {
            self.go(e);
        }
    }

    fn export_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let mut ev = None;
        let saving = self.busy == Busy::Saving;
        egui::Panel::bottom("nav").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!saving, egui::Button::new("Back")).clicked() {
                    ev = Some(Event::Back);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.add_enabled(!saving, egui::Button::new(RichText::new("Save as...").size(16.0))).clicked() {
                        self.pick(ctx, Pick::Save);
                    }
                    if self.saved.is_some() && ui.button("Clean another file").clicked() {
                        ev = Some(Event::Another);
                    }
                });
            });
        });
        ui.add_space(20.0);
        ui.vertical_centered(|ui| {
            ui.heading("Save the cleaned recording");
            ui.add_space(8.0);
            if let Some(i) = &self.input {
                ui.label(format!("Same format as the original: {}.", i.format));
                ui.weak("Another ending in the file name, such as .wav or .mp3, saves in that format.");
            }
            ui.add_space(8.0);
            if saving {
                ui.add(egui::Spinner::new());
                ui.label("Writing the file...");
            }
            ui.add_space(8.0);
            self.error_ui(ui);
            if let Some(p) = &self.saved {
                ui.colored_label(Color32::from_rgb(110, 200, 120), format!("Saved {}", p.display()));
            }
        });
        if let Some(e) = ev {
            self.go(e);
        }
    }
}

/// One stage: toggle, and while it is on, what was found, its previews and controls.
fn stage(ui: &mut egui::Ui, on: &mut bool, title: &str, finding: &str, row: impl FnOnce(&mut egui::Ui), controls: impl FnOnce(&mut egui::Ui)) {
    ui.add_space(4.0);
    ui.checkbox(on, RichText::new(title).strong());
    if *on {
        ui.indent(title, |ui| {
            ui.weak(finding);
            row(ui);
            controls(ui);
        });
    }
}

fn main() -> eframe::Result {
    let arg = std::env::args_os().nth(1).map(PathBuf::from);
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([760.0, 700.0]).with_min_inner_size([560.0, 480.0]).with_drag_and_drop(true),
        ..Default::default()
    };
    eframe::run_native("Voice cleanup", opts, Box::new(|cc| Ok(Box::new(App::new(arg, &cc.egui_ctx)))))
}
