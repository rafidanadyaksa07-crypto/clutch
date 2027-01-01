//! The window: saved clips, games and settings. Runs as its own process and ends when closed.
use crate::{
    config::{ClipWhen, Codec, Config, Detector, Game, Quality, Status},
    discord, games::{self, Found}, gsi, library::{self, Clip}, siege::{self, Siege}, tray, update::{self, Latest}, util,
};
use eframe::egui::*;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, mpsc::{Receiver, Sender, channel}},
    time::{Duration, Instant},
};
use windows::{
    Win32::{Graphics::Dwm::*, System::Com::*, UI::WindowsAndMessaging::*},
    core::w,
};

// Deep navy, one step lighter for each layer; orange only for the kill, playing, and the main action.
const SIDE: Color32 = Color32::from_rgb(0x0E, 0x14, 0x24);
const BG: Color32 = Color32::from_rgb(0x15, 0x1D, 0x31);
const CARD: Color32 = Color32::from_rgb(0x1E, 0x28, 0x41);
const RAISED: Color32 = Color32::from_rgb(0x2B, 0x38, 0x57);
const PICKED: Color32 = Color32::from_rgb(0x41, 0x58, 0x8C);
const TEXT: Color32 = Color32::from_rgb(0xEF, 0xF2, 0xF8);
const MUTED: Color32 = Color32::from_rgb(0xA3, 0xB0, 0xCB);
const ACCENT: Color32 = Color32::from_rgb(0xFF, 0x7D, 0x4D);
const LIVE: Color32 = Color32::from_rgb(0xFF, 0x52, 0x5C);
const READY: Color32 = Color32::from_rgb(0x58, 0xCF, 0xA0);
const WARN: Color32 = Color32::from_rgb(0xF5, 0xC4, 0x62);

#[derive(PartialEq, Clone, Copy)]
enum Tab { Clips, Games, Tips, Settings, Updates }

#[derive(PartialEq, Clone, Copy)]
enum Topic { Attack, Defend, Fights, Tricks, Strats, Maps, Bans, Season }

enum Thumb { Loading, Ready(TextureHandle), None }

/// Open the window again after it closes, as the new version.
static RESTART: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What the user asked to do with a clip.
#[derive(Clone, Copy)]
enum Act { Play, Send, Show, Delete }

struct App {
    tab: Tab,
    cfg: Config,
    saved: Config,
    status: Status,
    running: bool,
    clips: Vec<Clip>,
    filter: Option<String>,
    thumbs: HashMap<PathBuf, Thumb>,
    want: Sender<PathBuf>,
    got: Receiver<(PathBuf, Option<ColorImage>)>,
    next_poll: Instant,
    was_focused: bool,
    autostart: bool,
    cs2: (bool, bool),
    message: String,
    /// Good news, shown like `message` but not as a warning.
    notice: String,
    /// A clip on its way to Discord.
    sending: Option<Receiver<Result<(), String>>>,
    today: String,
    mark: TextureHandle,
    /// The game whose settings are unfolded.
    open_game: Option<usize>,
    siege: Arc<Siege>,
    /// A running download of new tips.
    tips_update: Option<Receiver<Result<(), String>>>,
    tips_error: bool,
    /// When the map or ban phase that the tips last jumped to was seen.
    followed: u64,
    /// A running check for, or download of, a new version.
    update: Option<Receiver<Result<Latest, String>>>,
    latest: Option<Latest>,
    update_error: String,
    /// A new version is in place and waits for a restart.
    updated: bool,
    topic: Topic,
    open_strat: Option<usize>,
    map: usize,
    /// Which tip is suggested for the next match.
    try_tip: usize,
    /// Installed games, once the scan is done.
    found: Option<Vec<Found>>,
    scan: Option<Receiver<Vec<Found>>>,
}

fn heading(s: impl Into<String>, size: f32) -> RichText {
    RichText::new(s).font(head(size)).color(TEXT)
}
fn head(size: f32) -> FontId { FontId::new(size, FontFamily::Name("head".into())) }
fn muted(s: impl Into<String>) -> RichText { RichText::new(s).color(MUTED) }
fn hint(s: impl Into<String>) -> RichText { muted(s).small() }

fn style(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let base = fonts.families[&FontFamily::Proportional].clone();
    let mut head = base.clone();
    let dir = PathBuf::from(std::env::var_os("WINDIR").unwrap_or("C:\\Windows".into())).join("Fonts");
    // Both ship with Windows 10 and later; the built-in font covers anything missing.
    if let Ok(b) = std::fs::read(dir.join("segoeui.ttf")) {
        fonts.font_data.insert("body".into(), Arc::new(FontData::from_owned(b)));
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "body".into());
        head.insert(0, "body".into());
    }
    if let Ok(b) = std::fs::read(dir.join("bahnschrift.ttf")) {
        let tweak = FontTweak { coords: epaint::text::VariationCoords::new([(b"wght", 600.0), (b"wdth", 88.0)]), y_offset_factor: 0.09, ..Default::default() };
        fonts.font_data.insert("head".into(), Arc::new(FontData::from_owned(b).tweak(tweak)));
        head.insert(0, "head".into());
    }
    fonts.families.insert(FontFamily::Name("head".into()), head);
    ctx.set_fonts(fonts);
    ctx.set_theme(Theme::Dark);
    ctx.all_styles_mut(|s| {
        for (k, size) in [(TextStyle::Body, 14.5), (TextStyle::Button, 14.5), (TextStyle::Small, 13.0)] {
            s.text_styles.insert(k, FontId::proportional(size));
        }
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(14.0, 6.0);
        s.spacing.interact_size.y = 32.0;
        s.spacing.combo_width = 150.0;
        s.spacing.slider_width = 210.0;
        s.spacing.menu_margin = Margin::same(6);
        s.interaction.selectable_labels = false;
        let v = &mut s.visuals;
        v.panel_fill = BG;
        v.window_fill = CARD;
        v.window_stroke = Stroke::new(1.0, PICKED);
        v.menu_corner_radius = CornerRadius::same(8);
        v.extreme_bg_color = SIDE;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = PICKED;
        v.selection.stroke = Stroke::new(1.5, ACCENT);
        v.slider_trailing_fill = true;
        for (w, fill) in [(&mut v.widgets.inactive, RAISED), (&mut v.widgets.hovered, Color32::from_rgb(0x37, 0x47, 0x6D)), (&mut v.widgets.active, PICKED), (&mut v.widgets.open, PICKED)] {
            w.bg_fill = fill;
            w.weak_bg_fill = fill;
            w.bg_stroke = Stroke::NONE;
            w.corner_radius = CornerRadius::same(7);
            w.expansion = 0.0;
        }
        v.widgets.inactive.fg_stroke = Stroke::new(1.5, TEXT);
        v.hyperlink_color = ACCENT;
    });
}

fn load_thumbs(want: Receiver<PathBuf>, got: Sender<(PathBuf, Option<ColorImage>)>, ctx: Context) {
    unsafe { let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED); }
    for path in want {
        let img = library::thumbnail(&path).ok().map(|(w, h, px)| ColorImage::from_rgba_unmultiplied([w, h], &px));
        if got.send((path, img)).is_err() { return }
        ctx.request_repaint();
    }
}

/// `2027-01-31` as people say it.
fn day_name(day: &str, today: &str) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    if day == today { return "Today".into() }
    let month = day.get(5..7).and_then(|m| m.parse::<usize>().ok()).and_then(|m| MONTHS.get(m.wrapping_sub(1)));
    let (Some(month), Some(d)) = (month, day.get(8..10)) else { return day.into() };
    let d = d.trim_start_matches('0');
    if day.get(..4) == today.get(..4) { format!("{d} {month}") } else { format!("{d} {month} {}", &day[..4]) }
}

fn size_text(bytes: u64) -> String {
    let mb = bytes as f64 / 1e6;
    if mb < 1000.0 { format!("{mb:.0} MB") } else { format!("{:.1} GB", mb / 1000.0) }
}

fn primary(text: &str) -> Button<'_> { Button::new(RichText::new(text).color(SIDE).strong()).fill(ACCENT) }

fn field<'a>(text: &'a mut String, width: f32) -> TextEdit<'a> {
    TextEdit::singleline(text).desired_width(width).margin(Margin::symmetric(10, 7))
}

fn focus_ring(ui: &Ui, r: &Response, radius: f32) {
    if r.has_focus() { ui.painter().rect_stroke(r.rect.expand(2.0), radius + 2.0, Stroke::new(1.5, ACCENT), StrokeKind::Outside); }
}

/// An on/off switch. `name` is read out by screen readers.
fn switch(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let (rect, mut r) = ui.allocate_exact_size(vec2(42.0, 24.0), Sense::click());
    if r.clicked() { *on = !*on; r.mark_changed() }
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, *on, name));
    let t = ui.ctx().animate_bool(r.id, *on);
    ui.painter().rect_filled(rect, 12.0, RAISED.lerp_to_gamma(READY, t));
    let x = lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    ui.painter().circle_filled(pos2(x, rect.center().y), 8.5, MUTED.lerp_to_gamma(SIDE, t));
    focus_ring(ui, &r, 12.0);
    r.on_hover_cursor(CursorIcon::PointingHand)
}

/// A few short options side by side.
fn choice<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) {
    Frame::new().fill(SIDE).corner_radius(9).inner_margin(3).show(ui, |ui| ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        ui.spacing_mut().button_padding.x = 12.0;
        for (v, name) in options {
            let on = value == v;
            let text = RichText::new(*name).color(if on { TEXT } else { MUTED });
            let r = ui.add(Button::new(text).fill(if on { PICKED } else { Color32::TRANSPARENT }));
            if r.clicked() { *value = *v }
        }
    }));
}

/// One of several options that need explaining.
fn option(ui: &mut Ui, on: bool, title: &str, text: &str) -> bool {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 52.0), Sense::click());
    r.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, on, format!("{title}. {text}")));
    let p = ui.painter();
    if on || r.hovered() { p.rect_filled(rect, 7.0, if on { RAISED } else { RAISED.gamma_multiply(0.45) }); }
    let dot = pos2(rect.left() + 22.0, rect.center().y);
    p.circle_stroke(dot, 7.5, Stroke::new(1.5, if on { ACCENT } else { MUTED }));
    if on { p.circle_filled(dot, 4.0, ACCENT); }
    p.text(rect.left_top() + vec2(44.0, 8.0), Align2::LEFT_TOP, title, FontId::proportional(14.5), TEXT);
    p.text(rect.left_top() + vec2(44.0, 28.0), Align2::LEFT_TOP, text, FontId::proportional(13.0), MUTED);
    focus_ring(ui, &r, 7.0);
    r.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

/// What a clip contains: each tick is a second, and the orange line is the kill.
fn timeline(ui: &mut Ui, before: u32, after: u32) {
    let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 84.0), Sense::hover());
    r.widget_info(|| WidgetInfo::labeled(Role::Label, true, format!("A clip runs from {before} seconds before the kill to {after} seconds after it")));
    let p = ui.painter();
    let bar = Rect::from_min_max(rect.left_top() + vec2(0.0, 24.0), rect.right_top() + vec2(0.0, 60.0));
    let step = bar.width() / (before + after) as f32;
    let kill = bar.left() + step * before as f32;
    let round = |l, r| CornerRadius { nw: l, sw: l, ne: r, se: r };
    p.rect_filled(Rect::from_x_y_ranges(bar.left()..=kill, bar.y_range()), round(7, 0), PICKED);
    p.rect_filled(Rect::from_x_y_ranges(kill..=bar.right(), bar.y_range()), round(0, 7), RAISED);
    for s in 1..before + after {
        let (x, tall) = (bar.left() + step * s as f32, (s as i32 - before as i32) % 5 == 0);
        p.vline(x, bar.bottom() - if tall { 13.0 } else { 7.0 }..=bar.bottom(), Stroke::new(1.0, MUTED.gamma_multiply(0.55)));
    }
    p.vline(kill, bar.top() - 5.0..=bar.bottom() + 5.0, Stroke::new(3.0, ACCENT));
    let kill_x = kill.clamp(rect.left() + 14.0, rect.right() - 14.0);
    p.text(pos2(kill_x, rect.top()), Align2::CENTER_TOP, "Kill", head(14.0), ACCENT);
    p.text(rect.left_bottom(), Align2::LEFT_BOTTOM, format!("{before} s before"), FontId::proportional(13.0), MUTED);
    p.text(rect.right_bottom(), Align2::RIGHT_BOTTOM, format!("{after} s after"), FontId::proportional(13.0), MUTED);
}

/// Lets the user place the area to read, drawn on a small picture of the screen.
fn screen_area(ui: &mut Ui, a: &mut [f32; 4]) {
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(160.0, 90.0), Sense::hover());
        let at = |x: f32, y: f32| rect.min + vec2(x, y) * rect.size();
        ui.painter().rect_filled(rect, 5.0, SIDE);
        ui.painter().rect(Rect::from_two_pos(at(a[0], a[1]), at(a[2], a[3])), 2.0, ACCENT.gamma_multiply(0.35), Stroke::new(1.5, ACCENT), StrokeKind::Inside);
        ui.add_space(8.0);
        Grid::new(ui.next_auto_id()).spacing(vec2(10.0, 8.0)).show(ui, |ui| {
            for (i, name) in ["Left", "Top", "Right", "Bottom"].into_iter().enumerate() {
                let mut pct = a[i] * 100.0;
                ui.label(muted(name));
                if ui.add(DragValue::new(&mut pct).range(0.0..=100.0).max_decimals(0).suffix("%")).changed() { a[i] = pct / 100.0 }
                if i % 2 == 1 { ui.end_row() }
            }
        });
    });
}

/// The first row of a card that folds open.
fn fold(ui: &mut Ui, size: Vec2, open: bool, title: &str, text: &str) -> Response {
    let (rect, r) = ui.allocate_exact_size(size, Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{title}. {text}")));
    let p = ui.painter();
    p.text(rect.left_top() + vec2(26.0, 1.0), Align2::LEFT_TOP, title, head(19.0), TEXT);
    p.text(rect.left_bottom() + vec2(26.0, -1.0), Align2::LEFT_BOTTOM, text, FontId::proportional(13.0), MUTED);
    arrow(ui, &r, open);
    focus_ring(ui, &r, 6.0);
    r.on_hover_cursor(CursorIcon::PointingHand)
}

fn arrow(ui: &Ui, r: &Response, open: bool) {
    let t = ui.ctx().animate_bool(r.id, open);
    let (o, turn) = (r.rect.left_center() + vec2(7.0, 0.0), emath::Rot2::from_angle(t * std::f32::consts::FRAC_PI_2));
    let at = |x, y| o + turn * vec2(x, y);
    ui.painter().add(Shape::line(vec![at(-2.5, -5.0), at(2.5, 0.0), at(-2.5, 5.0)], Stroke::new(2.0, if r.hovered() { TEXT } else { MUTED })));
}

fn dots(ui: &mut Ui) -> Response {
    let (rect, r) = ui.allocate_exact_size(vec2(30.0, 24.0), Sense::click());
    r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "More"));
    if r.hovered() { ui.painter().rect_filled(rect, 6.0, RAISED); }
    for i in -1..=1 { ui.painter().circle_filled(rect.center() + vec2(i as f32 * 6.0, 0.0), 1.8, if r.hovered() { TEXT } else { MUTED }); }
    focus_ring(ui, &r, 6.0);
    r
}

fn clip_menu(ui: &mut Ui, act: &mut Option<Act>) {
    ui.set_min_width(170.0);
    for (a, name) in [(Act::Play, "Play"), (Act::Send, "Send to Discord"), (Act::Show, "Show in folder"), (Act::Delete, "Move to Recycle Bin")] {
        if ui.button(name).clicked() { *act = Some(a); ui.close() }
    }
}

fn scroll(ui: &mut Ui, max_width: f32, add: impl FnOnce(&mut Ui)) {
    ScrollArea::vertical().auto_shrink(false).show(ui, |ui| {
        ui.set_max_width((ui.available_width() - 20.0).min(max_width));
        add(ui);
        ui.add_space(28.0);
    });
}

/// Whether this game cannot clip kills until the user does something.
fn needs(g: &Game, cs2: (bool, bool)) -> Option<&'static str> {
    match g.detector {
        _ if !g.enabled => None,
        Detector::KillFeed if g.player.trim().is_empty() => Some("Add your in-game name to clip kills"),
        Detector::Cs2 if cs2 == (true, false) => Some("Connect it to clip kills"),
        _ => None,
    }
}

fn start_scan(ctx: &Context) -> Receiver<Vec<Found>> {
    let ((tx, rx), ctx) = (channel(), ctx.clone());
    std::thread::spawn(move || { let _ = tx.send(games::scan()); ctx.request_repaint() });
    rx
}

fn start_tips_update(ctx: &Context, force: bool) -> Receiver<Result<(), String>> {
    let ((tx, rx), ctx) = (channel(), ctx.clone());
    std::thread::spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let _ = tx.send(siege::update(force).map_err(|e| e.to_string()));
        ctx.request_repaint();
    });
    rx
}

/// Looks for a new version of Clutch and, if wanted, installs it.
fn start_update(ctx: &Context, install: bool) -> Receiver<Result<Latest, String>> {
    let ((tx, rx), ctx) = (channel(), ctx.clone());
    std::thread::spawn(move || {
        unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
        let r = update::check().and_then(|l| { if install && l.is_newer() { update::install(&l)? } Ok(l) });
        let _ = tx.send(r.map_err(|e| e.to_string()));
        ctx.request_repaint();
    });
    rx
}

/// A map to ban out of those on offer, and why: one the user avoids, or else the one that most
/// players do not want to play.
fn map_to_ban<'a>(offered: &[&'a siege::Map], avoid: &[String]) -> Option<(&'a siege::Map, &'static str)> {
    if let Some(m) = offered.iter().find(|m| avoid.contains(&m.name)) { return Some((m, "You marked it as a map to avoid.")) }
    offered.iter().filter(|m| m.banned > 5.0).max_by(|a, b| a.banned.total_cmp(&b.banned))
        .map(|m| (*m, "Many players ban it. Keep it if your team knows it well."))
}

/// A row of names to pick from that wraps when the window is narrow.
fn chips<'a>(ui: &mut Ui, names: impl Iterator<Item = (&'a str, bool)>) -> Option<usize> {
    let mut picked = None;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::splat(6.0);
        for (i, (name, on)) in names.enumerate() {
            let text = RichText::new(name).color(if on { TEXT } else { MUTED });
            if ui.add(Button::new(text).fill(if on { PICKED } else { CARD }).corner_radius(16)).clicked() { picked = Some(i) }
        }
    });
    picked
}

fn card(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    Frame::new().fill(CARD).corner_radius(10).inner_margin(Margin::symmetric(18, 14)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.with_layout(Layout::top_down(Align::Min), add);
    });
}

fn tip_list(ui: &mut Ui, list: &[siege::Tip]) {
    for t in list {
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(vec2(210.0, 0.0), Layout::top_down(Align::Min), |ui| { ui.set_width(210.0); ui.label(heading(&t.name, 16.5)) });
            ui.add_space(8.0);
            ui.vertical(|ui| ui.label(muted(&t.text)));
        });
        ui.add_space(14.0);
    }
}

fn is_builtin(g: &Game) -> bool { g.found.is_empty() && Config::default().games.iter().any(|b| b.exe == g.exe) }

impl App {
    fn new(cc: &eframe::CreationContext) -> App {
        style(&cc.egui_ctx);
        let cfg = Config::load();
        let (want, want_rx) = channel();
        let (got_tx, got) = channel();
        let ctx = cc.egui_ctx.clone();
        std::thread::spawn(move || load_thumbs(want_rx, got_tx, ctx));
        let cs2 = (gsi::cs2_cfg_dir().is_some(), gsi::installed());
        let mark = ColorImage::from_rgba_unmultiplied([64, 64], &tray::icon_rgba(64, [255, 125, 77]));
        App {
            tab: match std::env::args().nth(2).as_deref() { Some("games") => Tab::Games, Some("tips") => Tab::Tips, Some("settings") => Tab::Settings, Some("updates") => Tab::Updates, _ => Tab::Clips },
            update: cfg.auto_update.then(|| start_update(&cc.egui_ctx, !update::is_dev_copy())),
            open_game: None, topic: Topic::Attack, open_strat: Some(0), map: 0, followed: 0,
            siege: Arc::new(siege::load()), tips_error: false, tips_update: cfg.update_tips.then(|| start_tips_update(&cc.egui_ctx, false)), try_tip: util::now() as usize / 7, found: None, scan: Some(start_scan(&cc.egui_ctx)),
            clips: library::scan(&cfg.clip_dir), saved: cfg.clone(), cfg, status: Status::load(), running: tray::running().is_some(),
            latest: None, update_error: String::new(), updated: false,
            filter: None, thumbs: HashMap::new(), want, got, next_poll: Instant::now(), was_focused: true,
            autostart: library::starts_with_windows(), cs2,
            message: String::new(), notice: String::new(), sending: None, today: util::timestamp()[..10].into(),
            mark: cc.egui_ctx.load_texture("mark", mark, TextureOptions::LINEAR),
        }
    }

    fn poll(&mut self, ctx: &Context) {
        for (path, img) in self.got.try_iter() {
            let t = match img {
                Some(i) => Thumb::Ready(ctx.load_texture(path.to_string_lossy(), i, TextureOptions::LINEAR)),
                None => Thumb::None,
            };
            self.thumbs.insert(path, t);
        }
        if let Some(list) = self.scan.as_ref().and_then(|s| s.try_recv().ok()) {
            self.scan = None;
            games::add_new(&mut self.cfg, &list);
            let first = self.found.replace(list).is_none();
            self.cs2 = (gsi::cs2_cfg_dir().is_some(), gsi::installed());
            if first && self.open_game.is_none() { self.open_game = self.cfg.games.iter().position(|g| self.need(g).is_some()) }
        }
        if let Some(r) = self.tips_update.as_ref().and_then(|u| u.try_recv().ok()) {
            self.tips_update = None;
            self.tips_error = r.is_err();
            match r { Ok(()) => self.siege = Arc::new(siege::load()), Err(e) => util::log(&format!("tips were not updated: {e}")) }
            self.map = self.map.min(self.siege.maps.len() - 1);
        }
        if let Some(r) = self.sending.as_ref().and_then(|u| u.try_recv().ok()) {
            self.sending = None;
            match r { Ok(()) => self.notice = "Sent to Discord.".into(), Err(e) => { self.notice.clear(); self.message = e } }
        }
        if let Some(r) = self.update.as_ref().and_then(|u| u.try_recv().ok()) {
            self.update = None;
            match r {
                Ok(l) => { self.latest = Some(l); self.update_error.clear() }
                Err(e) => { util::log(&format!("no update: {e}")); self.update_error = e }
            }
            self.updated = update::replaced();
        }
        let focused = ctx.input(|i| i.focused);
        let back = focused && !self.was_focused;
        self.was_focused = focused;
        if back || Instant::now() >= self.next_poll {
            self.next_poll = Instant::now() + Duration::from_secs(1);
            self.running = tray::running().is_some();
            self.updated = update::replaced();
            let s = if self.running { Status::load() } else { Status::default() };
            if back || s.clips_saved != self.status.clips_saved {
                self.today = util::timestamp()[..10].into();
                self.clips = library::scan(&self.cfg.clip_dir);
                self.thumbs.retain(|p, _| self.clips.iter().any(|c| c.path == *p));
            }
            self.status = s;
            self.follow_match();
            // The tray menu can change settings too.
            if self.cfg == self.saved && let Some(cfg) = Config::try_load() {
                self.saved = cfg.clone();
                self.cfg = cfg;
            }
        }
        // With the window in the background there is no need to refresh at all.
        // The tips are the exception: they follow the match, often on a second monitor.
        if focused || self.tab == Tab::Tips && self.running { ctx.request_repaint_after(Duration::from_secs(1)) }
    }

    /// The map being played, if it was seen recently.
    fn playing(&self) -> Option<usize> {
        let fresh = util::unix_time() < self.status.map_at + 45 * 60;
        self.siege.maps.iter().position(|m| fresh && m.name == self.status.map)
    }

    fn banning_maps(&self) -> bool { self.status.ban_at > self.status.map_at && util::unix_time() < self.status.ban_at + 90 }

    /// Opens the advice for a map, or for the ban phase, once when it starts.
    fn follow_match(&mut self) {
        if self.banning_maps() {
            if self.status.ban_at > self.followed + 90 { self.topic = Topic::Bans }
            self.followed = self.status.ban_at;
        } else if let Some(i) = self.playing() && (self.followed <= self.status.ban_at || self.map != i && self.status.map_at > self.followed) {
            (self.map, self.topic, self.followed) = (i, Topic::Maps, self.status.map_at);
        }
    }

    /// Saves settings once the user has finished typing or dragging.
    fn save_if_changed(&mut self, ctx: &Context) {
        if self.cfg == self.saved || ctx.input(|i| i.pointer.any_down()) || ctx.text_edit_focused() { return }
        match self.cfg.save() {
            Ok(()) => { tray::tell(tray::RELOAD); self.message.clear() }
            Err(e) => self.message = format!("Settings could not be saved: {e}"),
        }
        if self.cfg.clip_dir != self.saved.clip_dir { self.clips = library::scan(&self.cfg.clip_dir) }
        self.saved = self.cfg.clone();
    }

    fn on_this_pc(&self, g: &Game) -> bool {
        self.found.as_ref().is_none_or(|f| !is_builtin(g) || f.iter().any(|f| g.is(&f.exe)))
    }
    fn need(&self, g: &Game) -> Option<&'static str> { needs(g, self.cs2).filter(|_| self.found.is_some() && self.on_this_pc(g)) }
    fn any_need(&self) -> bool { self.cfg.games.iter().any(|g| self.need(g).is_some()) }

    fn sidebar(&mut self, ui: &mut Ui) {
        Panel::bottom("recorder").show_separator_line(false).frame(Frame::new().inner_margin(Margin { top: 12, bottom: 18, ..Margin::ZERO })).show(ui, |ui| self.recorder(ui));
        ui.horizontal(|ui| {
            ui.add(Image::new(&self.mark).fit_to_exact_size(vec2(26.0, 26.0)));
            ui.label(heading("Clutch", 23.0));
        });
        ui.add_space(18.0);
        ui.spacing_mut().item_spacing.y = 4.0;
        for (tab, name) in [(Tab::Clips, "Clips"), (Tab::Games, "Games"), (Tab::Tips, "Siege tips"), (Tab::Settings, "Settings"), (Tab::Updates, "Updates")] {
            let on = self.tab == tab;
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width(), 40.0), Sense::click());
            r.widget_info(|| WidgetInfo::selected(Role::Tab, true, on, name));
            if on || r.hovered() { ui.painter().rect_filled(rect, 8.0, if on { RAISED } else { CARD }); }
            ui.painter().text(rect.left_center() + vec2(14.0, 0.0), Align2::LEFT_CENTER, name, head(17.0), if on { TEXT } else { MUTED });
            let end = rect.right_center() - vec2(14.0, 0.0);
            if tab == Tab::Clips && !self.clips.is_empty() {
                ui.painter().text(end, Align2::RIGHT_CENTER, self.clips.len(), FontId::proportional(13.0), MUTED);
            }
            // A game that still needs something from the user.
            if tab == Tab::Games && self.any_need() { ui.painter().circle_filled(end - vec2(4.0, 0.0), 4.0, WARN); }
            if tab == Tab::Tips && (self.playing().is_some() || self.banning_maps()) { ui.painter().circle_filled(end - vec2(4.0, 0.0), 4.0, READY); }
            if tab == Tab::Updates && (self.updated || self.latest.as_ref().is_some_and(|l| l.is_newer())) { ui.painter().circle_filled(end - vec2(4.0, 0.0), 4.0, ACCENT); }
            focus_ring(ui, &r, 8.0);
            if r.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                self.tab = tab;
                if self.sending.is_none() { self.notice.clear() }
            }
        }
    }

    fn recorder(&mut self, ui: &mut Ui) {
        let (dot, title, text) = if !self.running { (MUTED, "Recorder is off", "Nothing is being clipped.".into()) }
            else if self.status.recording { (LIVE, "Recording", self.status.game.clone()) }
            else if self.cfg.enabled { (READY, "Ready", "Starts when you open a game.".into()) }
            else { (WARN, "Paused", "Nothing is being clipped.".to_string()) };
        ui.horizontal(|ui| {
            let (r, _) = ui.allocate_exact_size(vec2(10.0, 10.0), Sense::hover());
            ui.painter().circle_filled(r.center(), 5.0, dot);
            ui.label(heading(title, 16.0));
        });
        let r = ui.add(Label::new(hint(text)).truncate());
        if !self.status.detail.is_empty() { r.on_hover_text(&self.status.detail); }
        ui.add_space(4.0);
        let size = vec2(ui.available_width(), 36.0);
        if !self.running {
            if ui.add_sized(size, primary("Start recorder")).clicked() { tray::spawn("--tray") }
        } else if self.cfg.enabled {
            if ui.add_sized(size, Button::new("Pause")).clicked() { self.cfg.enabled = false }
        } else if ui.add_sized(size, primary("Resume")).clicked() { self.cfg.enabled = true }
    }

    fn clips_tab(&mut self, ui: &mut Ui) {
        if self.clips.is_empty() { return self.no_clips(ui) }
        ui.horizontal(|ui| {
            ui.label(heading("Clips", 28.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(20.0);
                if ui.button("Open folder").clicked() { library::open(&self.cfg.clip_dir) }
                ui.label(muted(format!("{} used", size_text(self.clips.iter().map(|c| c.bytes).sum()))));
            });
        });
        let mut games: Vec<String> = self.clips.iter().map(|c| c.game.clone()).collect();
        games.sort();
        games.dedup();
        if !self.filter.as_ref().is_some_and(|f| games.contains(f)) { self.filter = None }
        if games.len() > 1 {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                for f in std::iter::once(None).chain(games.into_iter().map(Some)) {
                    let on = self.filter == f;
                    let text = RichText::new(f.as_deref().unwrap_or("All games")).color(if on { TEXT } else { MUTED });
                    if ui.add(Button::new(text).fill(if on { PICKED } else { CARD }).corner_radius(16)).clicked() { self.filter = f }
                }
            });
        }
        ui.add_space(6.0);

        let shown: Vec<Clip> = self.clips.iter().filter(|c| self.filter.as_ref().is_none_or(|f| *f == c.game)).cloned().collect();
        let mut act = None;
        scroll(ui, f32::INFINITY, |ui| {
            let (gap, full) = (18.0, ui.available_width());
            self.latest(ui, &shown[0], full, &mut act);
            let cols = ((full + gap) / (230.0 + gap)).floor().max(1.0);
            let w = ((full - gap * (cols - 1.0)) / cols).floor();
            for day in shown[1..].chunk_by(|a, b| a.day == b.day) {
                ui.add_space(18.0);
                ui.label(heading(day_name(&day[0].day, &self.today), 18.0));
                for row in day.chunks(cols as usize) {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = gap;
                        for c in row { self.card(ui, c, w, &mut act) }
                    });
                    ui.add_space(8.0);
                }
            }
        });
        match act {
            Some((Act::Play, p)) => library::open(&p),
            Some((Act::Send, p)) => self.send(ui.ctx(), &p),
            Some((Act::Show, p)) => library::show_in_folder(&p),
            Some((Act::Delete, p)) => {
                if library::recycle(&p) { self.message.clear() } else { self.message = "The clip could not be deleted. It may be open in a player.".into() }
                self.clips = library::scan(&self.cfg.clip_dir);
            }
            None => {}
        }
    }

    fn send(&mut self, ctx: &Context, path: &std::path::Path) {
        self.message.clear();
        if !discord::is_webhook(&self.cfg.discord) {
            self.notice = "Connect a Discord channel first. It takes a minute and is only needed once.".into();
            self.tab = Tab::Settings;
            return;
        }
        if self.sending.is_some() { self.message = "Another clip is still being sent.".into(); return }
        let Some(clip) = self.clips.iter().find(|c| c.path == path).cloned() else { return };
        self.notice = format!("Sending \"{}\" to Discord. Keep this window open.", clip.title);
        let ((tx, rx), ctx, webhook) = (channel(), ctx.clone(), self.cfg.discord.clone());
        std::thread::spawn(move || {
            unsafe { let _ = CoInitializeEx(None, COINIT_MULTITHREADED); }
            let _ = tx.send(discord::send(&webhook, &clip).map_err(|e| e.to_string()));
            ctx.request_repaint();
        });
        self.sending = Some(rx);
    }

    fn no_clips(&mut self, ui: &mut Ui) {
        ui.set_max_width((ui.available_width() - 20.0).min(600.0));
        ui.add_space(50.0);
        ui.label(heading("No clips yet", 30.0));
        let missing = self.any_need();
        ui.label(muted(format!("Clutch saves your best moments while you play. Press {} to save the last {} seconds yourself.", self.cfg.hotkey, self.cfg.hotkey_secs)));
        ui.add_space(22.0);
        timeline(ui, self.cfg.before_secs, self.cfg.after_secs);
        ui.add_space(22.0);
        if missing {
            if ui.add(primary("Set up your games").min_size(vec2(0.0, 36.0))).clicked() { self.tab = Tab::Games }
        } else if ui.button("See your games").clicked() { self.tab = Tab::Games }
    }

    /// The newest clip, large, with its details beside it.
    fn latest(&mut self, ui: &mut Ui, c: &Clip, full: f32, act: &mut Option<(Act, PathBuf)>) {
        let w = (full * 0.58).min(620.0).floor();
        let mut a = None;
        ui.horizontal_top(|ui| {
            self.picture(ui, c, vec2(w, (w * 0.6).floor()), 10.0, &mut a);
            ui.add_space(14.0);
            ui.vertical(|ui| {
                ui.add_space((w * 0.3 - 84.0).max(0.0));
                ui.label(heading(&c.title, 30.0));
                ui.label(&c.game);
                ui.label(muted(format!("{} at {}, {}", day_name(&c.day, &self.today), c.time, size_text(c.bytes))));
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.add(primary("Play").min_size(vec2(84.0, 36.0))).clicked() { a = Some(Act::Play) }
                    if ui.add(Button::new("Send to Discord").min_size(vec2(0.0, 36.0))).clicked() { a = Some(Act::Send) }
                    Popup::menu(&dots(ui)).show(|ui| clip_menu(ui, &mut a));
                });
            });
        });
        if let Some(a) = a { *act = Some((a, c.path.clone())) }
    }

    fn picture(&mut self, ui: &mut Ui, c: &Clip, size: Vec2, radius: f32, act: &mut Option<Act>) {
        let (rect, r) = ui.allocate_exact_size(size, Sense::click());
        let r = r.on_hover_cursor(CursorIcon::PointingHand);
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Play {} in {}", c.title, c.game)));
        if ui.is_rect_visible(rect) {
            ui.painter().rect_filled(rect, radius, CARD);
            match self.thumbs.get(&c.path) {
                Some(Thumb::Ready(t)) => {
                    // Fill the frame and trim whichever side is too long.
                    let (img, want) = (t.resolution_vec2(), rect.aspect_ratio());
                    let cut = if img.x / img.y > want { vec2((1.0 - want * img.y / img.x) / 2.0, 0.0) } else { vec2(0.0, (1.0 - img.x / img.y / want) / 2.0) };
                    Image::new(t).uv(Rect::from_min_max(cut.to_pos2(), (Vec2::splat(1.0) - cut).to_pos2())).corner_radius(radius).paint_at(ui, rect);
                }
                Some(Thumb::None) => { ui.painter().text(rect.center(), Align2::CENTER_CENTER, "No preview", FontId::proportional(13.0), MUTED); }
                Some(Thumb::Loading) => {}
                None => { let _ = self.want.send(c.path.clone()); self.thumbs.insert(c.path.clone(), Thumb::Loading); }
            }
            if r.hovered() || r.has_focus() {
                let o = rect.center();
                ui.painter().rect_filled(rect, radius, Color32::from_black_alpha(70));
                ui.painter().circle_filled(o, 25.0, ACCENT);
                ui.painter().add(Shape::convex_polygon(vec![o + vec2(-6.5, -10.5), o + vec2(11.0, 0.0), o + vec2(-6.5, 10.5)], SIDE, Stroke::NONE));
            }
            focus_ring(ui, &r, radius);
        }
        if r.clicked() { *act = Some(Act::Play) }
        r.context_menu(|ui| clip_menu(ui, act));
    }

    fn card(&mut self, ui: &mut Ui, c: &Clip, w: f32, act: &mut Option<(Act, PathBuf)>) {
        let mut a = None;
        ui.allocate_ui(vec2(w, w * 0.6 + 52.0), |ui| ui.vertical(|ui| {
            ui.set_width(w);
            ui.spacing_mut().item_spacing = vec2(8.0, 3.0);
            self.picture(ui, c, vec2(w, (w * 0.6).floor()), 8.0, &mut a);
            ui.add_space(3.0);
            ui.allocate_ui_with_layout(vec2(w, 24.0), Layout::right_to_left(Align::Center), |ui| {
                Popup::menu(&dots(ui)).show(|ui| clip_menu(ui, &mut a));
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| ui.add(Label::new(heading(&c.title, 16.5)).truncate()));
            });
            ui.add(Label::new(hint(format!("{}, {}, {}", c.time, c.game, size_text(c.bytes)))).truncate());
        }));
        if let Some(a) = a { *act = Some((a, c.path.clone())) }
    }

    fn games_tab(&mut self, ui: &mut Ui) {
        let (here, other): (Vec<usize>, Vec<usize>) = (0..self.cfg.games.len()).partition(|i| self.on_this_pc(&self.cfg.games[*i]));
        ui.horizontal(|ui| {
            ui.label(heading("Games", 28.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(20.0);
                if self.scan.is_some() { ui.label(muted("Looking for your games")); ui.spinner(); return }
                if ui.button("Scan again").on_hover_text("Looks through your Steam, Epic, Ubisoft and Riot libraries").clicked() { self.scan = Some(start_scan(ui.ctx())) }
                ui.label(muted(format!("{} on this PC", here.len())));
            });
        });
        ui.add_space(6.0);
        scroll(ui, f32::INFINITY, |ui| {
            let mut remove = None;
            for i in here { if self.game_box(ui, i) { remove = Some(i) } }
            ui.add_space(4.0);
            if ui.button("Add a game").on_hover_text("For a game the scan did not find").clicked() {
                self.cfg.games.push(Game { name: "New game".into(), ..Default::default() });
                self.open_game = Some(self.cfg.games.len() - 1);
            }
            if !other.is_empty() {
                ui.add_space(20.0);
                ui.label(heading("Ready if you install them", 18.0));
                for i in other { if self.game_box(ui, i) { remove = Some(i) } }
            }
            if let Some(i) = remove {
                let g = self.cfg.games.remove(i);
                if !g.found.is_empty() { self.cfg.removed.push(g.found) }
                self.open_game = None;
            }
        });
    }

    fn game_box(&mut self, ui: &mut Ui, i: usize) -> bool {
        Frame::new().fill(CARD).corner_radius(10).inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            self.game_head(ui, i);
            if self.open_game != Some(i) || !self.cfg.games[i].enabled { return false }
            ui.add_space(6.0);
            let remove = self.game(ui, i);
            ui.add_space(6.0);
            remove
        }).inner
    }
    fn game_head(&mut self, ui: &mut Ui, i: usize) {
        let open = self.open_game == Some(i);
        let need = self.need(&self.cfg.games[i]);
        let here = self.on_this_pc(&self.cfg.games[i]);
        let g = &mut self.cfg.games[i];
        let state = match (need, g.detector) {
            _ if !g.enabled => "Off",
            (Some(n), _) => n,
            _ if !here => "Not found on this PC",
            (_, Detector::Manual) if !g.found.is_empty() => "Found in your library. Clips when you press the hotkey",
            (_, Detector::Manual) => "Clips only when you press the hotkey",
            _ => match g.clip_when() {
                ClipWhen::Highlights => "Clips highlights",
                ClipWhen::RoundWon => "Clips kills that win the round",
                ClipWhen::EveryKill => "Clips every kill",
            },
        };
        ui.horizontal(|ui| {
            let (rect, r) = ui.allocate_exact_size(vec2(ui.available_width() - 54.0, 46.0), if g.enabled { Sense::click() } else { Sense::hover() });
            r.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("{}. {state}", g.name)));
            let p = ui.painter();
            p.text(rect.left_top() + vec2(26.0, 1.0), Align2::LEFT_TOP, &g.name, head(19.0), if g.enabled { TEXT } else { MUTED });
            p.text(rect.left_bottom() + vec2(26.0, -1.0), Align2::LEFT_BOTTOM, state, FontId::proportional(13.0), if need.is_some() { WARN } else { MUTED });
            if g.enabled { arrow(ui, &r, open) }
            focus_ring(ui, &r, 6.0);
            if r.clicked() { self.open_game = if open { None } else { Some(i) } }
            if g.enabled { r.on_hover_cursor(CursorIcon::PointingHand); }
            let name = format!("Record {}", g.name);
            if switch(ui, &mut g.enabled, &name).on_hover_text("Record this game").changed() && g.enabled { self.open_game = Some(i) }
        });
    }

    /// One game's settings; true when it should be removed.
    fn game(&mut self, ui: &mut Ui, i: usize) -> bool {
        let builtin = is_builtin(&self.cfg.games[i]);
        let mut connect = false;
        let (found, connected) = self.cs2;
        let g = &mut self.cfg.games[i];
        if !builtin {
            ui.horizontal(|ui| {
                ui.vertical(|ui| { ui.label("Name"); ui.add(field(&mut g.name, 200.0)); });
                ui.vertical(|ui| { ui.label("Program file"); ui.add(field(&mut g.exe, 200.0).hint_text("game.exe")); });
            });
            ui.add_space(4.0);
            choice(ui, &mut g.detector, &[(Detector::Manual, "Hotkey only"), (Detector::KillFeed, "Clip kills")]);
            ui.add_space(4.0);
        }
        match g.detector {
            Detector::Manual => { ui.label(hint("Clip kills works in games that show a kill feed with your name in it.")); }
            Detector::Cs2 => {
                if !found { ui.label(muted("Install Counter-Strike 2 through Steam, then connect it here.")); }
                else if connected { ui.label(muted("Connected. Restart the game if it was open when you connected it.")); }
                else {
                    ui.label(muted("Counter-Strike 2 reports your kills to Clutch itself, once you allow it. This adds one small settings file to the game's cfg folder."));
                    connect = ui.add(primary("Connect")).clicked();
                }
                ui.add_space(6.0);
            }
            Detector::KillFeed => {
                ui.label("Your in-game name");
                ui.add(field(&mut g.player, 300.0).hint_text("Exactly as in the kill feed"));
                let auto = !g.player.is_empty() && g.player == g.found_player;
                ui.label(hint(if auto { "Found through the Riot Client. Change it if it is not yours." } else { "If you use several names, separate them with commas." }));
                ui.add_space(8.0);
            }
        }
        if g.detector != Detector::Manual {
            ui.label("What to clip");
            ui.scope(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (w, name, text) in [
                    (ClipWhen::Highlights, "Highlights", "Multikills, aces, and kills that win the round"),
                    (ClipWhen::RoundWon, "Only kills that win the round", "Your team wins within 10 seconds of your last kill, and you survive it"),
                    (ClipWhen::EveryKill, "Every kill", "Kills close together become one clip"),
                ] {
                    if option(ui, g.clip_when() == w, name, text) { g.when = Some(w) }
                }
            });
        }
        if g.detector == Detector::KillFeed {
            let seen = self.status.feed_game == g.name;
            let read = |ui: &mut Ui, text: &str| {
                ui.label(muted("Last text read there"));
                if seen && !text.is_empty() { ui.label(text); } else { ui.label("Nothing yet. Play a round, then look here again."); }
            };
            ui.add_space(6.0);
            CollapsingHeader::new("If kills are missed").id_salt(("feed", i)).show(ui, |ui| {
                ui.label(muted("Move the orange box over the game's kill feed."));
                screen_area(ui, &mut g.feed);
                read(ui, &self.status.feed_text);
            });
            if g.follows_rounds() {
                CollapsingHeader::new("If round wins are missed").id_salt(("win", i)).show(ui, |ui| {
                    ui.label(muted("Words the game shows when you win a round, separated by commas"));
                    ui.add(field(&mut g.win_words, 300.0));
                    ui.label(muted("Move the orange box over the place where they appear."));
                    screen_area(ui, &mut g.win_area);
                    read(ui, &self.status.win_text);
                });
            }
        }
        let mut remove = false;
        if !builtin {
            ui.add_space(6.0);
            remove = ui.button("Remove this game").clicked();
        }
        if connect {
            match gsi::install(&self.cfg) { Ok(()) => self.message.clear(), Err(e) => self.message = e.to_string() }
            self.cs2 = (found, gsi::installed());
        }
        remove
    }

    fn tips_tab(&mut self, ui: &mut Ui) {
        let siege = self.siege.clone();
        ui.horizontal(|ui| {
            ui.label(heading("Siege tips", 28.0));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.add_space(20.0);
                if self.tips_update.is_some() { ui.label(muted("Looking for new tips")); ui.spinner(); return }
                if ui.button("Check for new tips").clicked() { self.tips_update = Some(start_tips_update(ui.ctx(), true)) }
                if self.tips_error { ui.label(RichText::new("Could not download new tips").color(WARN)); }
                else { ui.label(muted(format!("From {}", day_name(&siege.updated, &self.today).replace("Today", "today")))); }
            });
        });
        ui.add_space(4.0);
        choice(ui, &mut self.topic, &[(Topic::Attack, "Attack"), (Topic::Defend, "Defend"), (Topic::Fights, "Gunfights"), (Topic::Tricks, "Tricks"),
            (Topic::Strats, "Strats"), (Topic::Maps, "Maps"), (Topic::Bans, "Bans"), (Topic::Season, "Season")]);
        ui.add_space(8.0);
        // Each topic keeps its own scroll position.
        ui.push_id(self.topic as u8, |ui| scroll(ui, 760.0, |ui| {
            let list = match self.topic {
                Topic::Attack => &siege.attack,
                Topic::Defend => &siege.defend,
                Topic::Fights => &siege.fights,
                Topic::Tricks => &siege.tricks,
                Topic::Season => { ui.label(muted(&siege.season_name)); ui.add_space(6.0); return tip_list(ui, &siege.season) }
                Topic::Maps => return self.maps(ui, &siege),
                Topic::Bans => return self.bans(ui, &siege),
                Topic::Strats => return siege.strats.iter().enumerate().for_each(|(i, s)| self.strat(ui, i, s)),
            };
            self.try_this(ui, list);
            tip_list(ui, list);
        }));
    }

    fn maps(&mut self, ui: &mut Ui, siege: &Siege) {
        if let Some(i) = chips(ui, siege.maps.iter().enumerate().map(|(i, m)| (m.name.as_str(), self.map == i))) { self.map = i }
        let m = &siege.maps[self.map];
        ui.add_space(14.0);
        ui.horizontal(|ui| {
            ui.label(heading(&m.name, 26.0));
            if self.playing() == Some(self.map) { ui.label(RichText::new("You are playing this map").color(READY)); }
        });
        ui.add_space(2.0);
        Grid::new("sites").spacing(vec2(24.0, 5.0)).min_row_height(20.0).show(ui, |ui| for s in &m.sites {
            ui.label(muted(&s.floor));
            ui.label(&s.rooms);
            ui.end_row();
        });
        ui.add_space(16.0);
        ui.columns(2, |cols| {
            for (ui, (side, lines, ban)) in cols.iter_mut().zip([("Attacking", &m.attack, &m.ban_attacking), ("Defending", &m.defend, &m.ban_defending)]) {
                card(ui, |ui| {
                    ui.label(heading(side, 18.0));
                    let part = |ui: &mut Ui, name: &str, text: &str| {
                        ui.add_space(4.0);
                        ui.label(RichText::new(name).color(ACCENT));
                        ui.add_space(-6.0);
                        ui.label(text);
                    };
                    for line in lines {
                        // The site the advice is about stands out, so it can be found mid-match.
                        match line.split_once(": ").filter(|(site, rest)| site.len() < 14 && rest.is_char_boundary(1)) {
                            Some((site, rest)) => part(ui, site, &(rest[..1].to_uppercase() + &rest[1..])),
                            None => { ui.add_space(4.0); ui.label(line); }
                        }
                    }
                    part(ui, "Ban", ban);
                });
            }
        });
        if !m.lineups.is_empty() {
            ui.add_space(18.0);
            ui.label(heading("Lineups from competitive teams", 18.0));
            for l in &m.lineups {
                ui.add_space(4.0);
                ui.label(format!("{} {}", l.side, l.site));
                ui.label(muted(&l.operators));
                ui.label(muted(&l.idea));
            }
            ui.label(hint(format!("From {}", m.lineups[0].credit)));
        }
        ui.add_space(18.0);
        ui.label(heading("Step-by-step plans that suit this map", 18.0));
        ui.horizontal_wrapped(|ui| for p in &m.plans {
            let Some(i) = siege.strats.iter().position(|s| s.name == *p) else { continue };
            if ui.button(p).clicked() { (self.topic, self.open_strat) = (Topic::Strats, Some(i)) }
        });
        ui.add_space(8.0);
        ui.label(muted(format!("Popular defenders here: {}", m.picks)));
        ui.label(hint(&siege.maps_checked));
    }

    fn bans(&mut self, ui: &mut Ui, siege: &Siege) {
        if self.banning_maps() {
            let offered: Vec<&siege::Map> = siege.maps.iter().filter(|m| self.status.ban_maps.contains(&m.name)).collect();
            card(ui, |ui| {
                ui.label(hint(format!("On offer: {}", self.status.ban_maps.join(", "))));
                match map_to_ban(&offered, &self.cfg.avoid_maps) {
                    Some((m, why)) => { ui.label(heading(format!("Ban {}", m.name), 22.0)); ui.label(muted(why)); }
                    None => { ui.label(heading("Ban the one you know least", 22.0)); }
                }
            });
            ui.add_space(18.0);
        }
        ui.label(heading("Maps", 20.0));
        ui.label(muted("Pick the maps you would rather not play. When Clutch sees the map ban phase, it suggests one of them."));
        ui.add_space(2.0);
        let avoid = &mut self.cfg.avoid_maps;
        if let Some(i) = chips(ui, siege.maps.iter().map(|m| (m.name.as_str(), avoid.contains(&m.name)))) {
            let name = &siege.maps[i].name;
            if avoid.contains(name) { avoid.retain(|a| a != name) } else { avoid.push(name.clone()) }
        }
        ui.add_space(16.0);
        tip_list(ui, &siege.bans.maps);
        ui.add_space(14.0);
        ui.label(heading("Operators", 20.0));
        ui.add_space(4.0);
        tip_list(ui, &siege.bans.operators);
        ui.columns(2, |cols| {
            for (ui, (title, list)) in cols.iter_mut().zip([("Ban while attacking", &siege.bans.defenders), ("Ban while defending", &siege.bans.attackers)]) {
                card(ui, |ui| {
                    ui.label(heading(title, 18.0));
                    for b in list {
                        ui.add_space(4.0);
                        ui.horizontal(|ui| { ui.spacing_mut().interact_size.y = 18.0; ui.label(RichText::new(&b.name).color(ACCENT)); ui.label(hint(&b.rate)) });
                        ui.add_space(-6.0);
                        ui.label(&b.text);
                    }
                });
            }
        });
        ui.add_space(8.0);
        ui.label(hint(&siege.bans.checked));
    }

    /// One tip to concentrate on; nobody can practise eight at once.
    fn try_this(&mut self, ui: &mut Ui, list: &[siege::Tip]) {
        let name = &list[self.try_tip % list.len()].name;
        Frame::new().fill(CARD).corner_radius(10).inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(hint("Work on this in your next match"));
                ui.label(heading(name, 19.0));
            });
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| if ui.button("Another one").clicked() { self.try_tip += 1 });
        }));
        ui.add_space(16.0);
    }

    fn strat(&mut self, ui: &mut Ui, i: usize, s: &siege::Strat) {
        let open = self.open_strat == Some(i);
        Frame::new().fill(CARD).corner_radius(10).inner_margin(Margin::symmetric(18, 12)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            let size = vec2(ui.available_width(), 46.0);
            if fold(ui, size, open, &s.name, &s.goal).clicked() { self.open_strat = if open { None } else { Some(i) } }
            if !open { return }
            ui.add_space(6.0);
            for t in &s.team {
                ui.horizontal(|ui| {
                    ui.add_space(26.0);
                    ui.allocate_ui_with_layout(vec2(230.0, 22.0), Layout::left_to_right(Align::Center), |ui| { ui.set_min_width(230.0); ui.label(&t.name) });
                    ui.label(muted(&t.text));
                });
            }
            if !s.team.is_empty() { ui.add_space(10.0) }
            for (n, step) in s.steps.iter().enumerate() {
                ui.horizontal_top(|ui| {
                    ui.add_space(26.0);
                    let (r, _) = ui.allocate_exact_size(vec2(24.0, 24.0), Sense::hover());
                    ui.painter().circle_filled(r.center(), 12.0, PICKED);
                    ui.painter().text(r.center(), Align2::CENTER_CENTER, n + 1, head(13.0), TEXT);
                    ui.vertical(|ui| { ui.add_space(1.0); ui.label(step) });
                });
            }
            ui.add_space(6.0);
        });
    }

    fn updates_tab(&mut self, ui: &mut Ui) {
        ui.label(heading("Updates", 28.0));
        ui.add_space(6.0);
        let newer = self.latest.as_ref().is_some_and(|l| l.is_newer());
        let (title, text) = if self.updated { ("Restart to finish updating", "The new version is ready. The recorder restarts by itself when no game is running.") }
            else if self.update.is_some() { ("Checking for updates", "A new version is downloaded at the same time.") }
            else if !self.update_error.is_empty() { ("Could not update", self.update_error.as_str()) }
            else if self.latest.is_none() { ("Not checked yet", "Automatic updates are off.") }
            else if newer && update::is_dev_copy() { ("A new version is available", "This copy was just built from the code, so it does not update itself.") }
            else if newer { ("A new version is available", "It takes a few seconds to install.") }
            else { ("Clutch is up to date", "You have the newest version from GitHub.") };
        let (mut check, mut install, mut restart) = (false, false, false);
        scroll(ui, 720.0, |ui| {
            card(ui, |ui| { ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.set_width((ui.available_width() - 190.0).max(200.0));
                    ui.label(heading(title, 20.0));
                    ui.label(muted(text));
                    let build = match update::build() { 0 => "Built from the code on this PC".to_string(), n => format!("You have build {n}") };
                    ui.label(hint(build));
                });
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let size = vec2(0.0, 36.0);
                    if self.updated { restart = ui.add(primary("Restart Clutch").min_size(size)).clicked() }
                    else if self.update.is_some() { ui.spinner(); }
                    else if newer && !update::is_dev_copy() { install = ui.add(primary("Update now").min_size(size)).clicked() }
                    else { check = ui.add(Button::new("Check for updates").min_size(size)).clicked() }
                });
            }); });
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                switch(ui, &mut self.cfg.auto_update, "Update automatically");
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label("Update automatically");
                    ui.label(hint("Checks GitHub every 6 hours and never interrupts a recording"));
                });
            });
            ui.add_space(22.0);
            ui.horizontal(|ui| {
                ui.label(heading("Latest pushes on GitHub", 20.0));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.button("Open GitHub").clicked() { library::open(std::path::Path::new(env!("CARGO_PKG_REPOSITORY"))) }
                });
            });
            ui.add_space(4.0);
            match &self.latest {
                Some(l) => for p in &l.pushes {
                    ui.horizontal_top(|ui| {
                        ui.allocate_ui_with_layout(vec2(130.0, 0.0), Layout::top_down(Align::Min), |ui| { ui.set_width(130.0); ui.label(muted(day_name(&p.date, &self.today))) });
                        ui.vertical(|ui| ui.label(&p.title));
                    });
                },
                None => { ui.label(muted("They appear here after a successful check.")); }
            }
            ui.add_space(6.0);
            ui.label(hint("A push shows up here once GitHub has tested and built it, usually within 15 minutes."));
        });
        if check || install { self.update = Some(start_update(ui.ctx(), install || self.cfg.auto_update && !update::is_dev_copy())) }
        if restart {
            RESTART.store(true, std::sync::atomic::Ordering::Relaxed);
            ui.ctx().send_viewport_cmd(ViewportCommand::Close);
        }
    }

    fn settings_tab(&mut self, ui: &mut Ui) {
        ui.label(heading("Settings", 28.0));
        ui.add_space(6.0);
        scroll(ui, 720.0, |ui| {
            let c = &mut self.cfg;
            let row = |ui: &mut Ui, name: &str, about: &str, add: &mut dyn FnMut(&mut Ui)| {
                ui.horizontal(|ui| {
                    let h = if about.is_empty() { 38.0 } else { 46.0 };
                    ui.allocate_ui_with_layout(vec2(220.0, h), Layout::top_down(Align::Min).with_main_align(Align::Center), |ui| {
                        ui.set_min_size(vec2(220.0, h));
                        ui.spacing_mut().item_spacing.y = 1.0;
                        ui.add_space(if about.is_empty() { 9.0 } else { 3.0 });
                        ui.label(name);
                        if !about.is_empty() { ui.label(hint(about)); }
                    });
                    add(ui);
                });
            };
            let section = |ui: &mut Ui, name: &str| { ui.add_space(26.0); ui.label(heading(name, 20.0)); ui.add_space(2.0); };

            ui.label(heading("Around a kill", 20.0));
            ui.add_space(6.0);
            timeline(ui, c.before_secs, c.after_secs);
            ui.add_space(6.0);
            row(ui, "Before the first kill", "", &mut |ui| { ui.add(Slider::new(&mut c.before_secs, 3..=60).suffix(" s")); });
            row(ui, "After the last kill", "", &mut |ui| { ui.add(Slider::new(&mut c.after_secs, 1..=30).suffix(" s")); });
            row(ui, "Clip deaths too", "In games set to every kill", &mut |ui| { switch(ui, &mut c.clip_deaths, "Clip deaths too"); });

            section(ui, "Save a moment yourself");
            row(ui, "Hotkey", "", &mut |ui| {
                ui.add(field(&mut c.hotkey, 130.0));
                if tray::parse_hotkey(&c.hotkey).is_none() { ui.label(RichText::new("Try Alt+F8 or Ctrl+Shift+K").color(WARN)); }
            });
            row(ui, "Saves the last", "", &mut |ui| { ui.add(Slider::new(&mut c.hotkey_secs, 5..=120).suffix(" s")); });
            row(ui, "Play a sound", "So you know it was saved", &mut |ui| { switch(ui, &mut c.sound, "Play a sound"); });

            section(ui, "Discord");
            row(ui, "Webhook link", "Keep it private", &mut |ui| {
                let w = ui.available_width() - 130.0;
                ui.add(field(&mut c.discord, w).password(true).hint_text("https://discord.com/api/webhooks/..."));
                if c.discord.trim().is_empty() { ui.label(muted("Not connected")); }
                else if discord::is_webhook(&c.discord) { ui.label(RichText::new("Ready").color(READY)); }
                else { ui.label(RichText::new("Not a webhook link").color(WARN)); }
            });
            ui.label(hint("In Discord, on a server you manage: Edit Channel, Integrations, Webhooks, New Webhook, Copy Webhook URL. Everyone in that channel sees the clips you send. Clips over 10 MB are sent as a smaller copy."));

            section(ui, "Picture and sound");
            row(ui, "Quality", "", &mut |ui| choice(ui, &mut c.quality, &[(Quality::Compact, "Compact"), (Quality::Balanced, "Balanced"), (Quality::High, "High")]));
            row(ui, "Resolution", "", &mut |ui| choice(ui, &mut c.height, &[(0, "Same as game"), (1440, "1440p"), (1080, "1080p"), (720, "720p")]));
            row(ui, "Frames per second", "", &mut |ui| choice(ui, &mut c.fps, &[(30, "30"), (60, "60"), (90, "90"), (120, "120")]));
            let about = if c.codec == Codec::H264 { "H.264 plays everywhere" } else { "Smaller, but some apps can't play it" };
            row(ui, "Format", about, &mut |ui| choice(ui, &mut c.codec, &[(Codec::H264, "H.264"), (Codec::Hevc, "HEVC")]));
            row(ui, "Record my microphone", "", &mut |ui| { switch(ui, &mut c.record_mic, "Record my microphone"); });
            let h = if c.height == 0 { 1200 } else { c.height };
            let rounds = c.games.iter().any(|g| g.enabled && g.follows_rounds());
            let mbps = c.bitrate(h * 16 / 10, h) as f64 / 1e6;
            ui.add_space(4.0);
            Frame::new().fill(CARD).corner_radius(8).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                ui.label(muted(format!("At {}x{h}, a minute of clip takes about {:.0} MB. While you play, recent footage uses about {:.0} MB of memory.",
                    h * 16 / 10, mbps * 60.0 / 8.0, mbps * (c.buffer_secs(rounds) + 2) as f64 / 8.0)));
            });

            section(ui, "On this PC");
            row(ui, "Save clips in", "", &mut |ui| {
                let mut dir = c.clip_dir.to_string_lossy().into_owned();
                let w = ui.available_width() - 24.0;
                if ui.add(field(&mut dir, w)).changed() { c.clip_dir = dir.into() }
            });
            row(ui, "Get new Siege tips", "One small file from GitHub", &mut |ui| { switch(ui, &mut c.update_tips, "Get new Siege tips"); });
            let mut auto = self.autostart;
            row(ui, "Start with Windows", "Only the recorder, not this window", &mut |ui| { switch(ui, &mut auto, "Start with Windows"); });
            if auto != self.autostart {
                library::set_start_with_windows(auto);
                self.autostart = library::starts_with_windows();
            }
        });
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut Ui, _: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll(&ctx);
        Panel::left("side").exact_size(208.0).resizable(false).show_separator_line(false)
            .frame(Frame::new().fill(SIDE).inner_margin(Margin { left: 16, right: 16, top: 16, bottom: 0 })).show(ui, |ui| self.sidebar(ui));
        CentralPanel::default().frame(Frame::new().fill(BG).inner_margin(Margin { left: 28, right: 8, top: 20, bottom: 0 })).show(ui, |ui| {
            for text in [&self.status.error, &self.message] {
                if text.is_empty() { continue }
                Frame::new().fill(WARN.gamma_multiply(0.16)).corner_radius(8).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 20.0);
                    ui.label(RichText::new(text).color(WARN));
                });
                ui.add_space(6.0);
            }
            if !self.notice.is_empty() {
                Frame::new().fill(CARD).corner_radius(8).inner_margin(Margin::symmetric(14, 10)).show(ui, |ui| {
                    ui.set_width(ui.available_width() - 20.0);
                    ui.horizontal(|ui| { if self.sending.is_some() { ui.spinner(); } ui.label(&self.notice) });
                });
                ui.add_space(6.0);
            }
            match self.tab {
                Tab::Clips => self.clips_tab(ui),
                Tab::Games => self.games_tab(ui),
                Tab::Tips => self.tips_tab(ui),
                Tab::Settings => self.settings_tab(ui),
                Tab::Updates => self.updates_tab(ui),
            }
        });
        self.save_if_changed(&ctx);
    }
    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if self.cfg != self.saved && self.cfg.save().is_ok() { tray::tell(tray::RELOAD); }
    }
}

/// Colours the title bar like the sidebar (Windows 11; older versions keep their own colour).
fn tint_title_bar(cc: &eframe::CreationContext) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) else { return };
    let color = u32::from_le_bytes([SIDE.r(), SIDE.g(), SIDE.b(), 0]);
    unsafe {
        let hwnd = windows::Win32::Foundation::HWND(h.hwnd.get() as _);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &color as *const u32 as _, 4);
    }
}

pub fn run() -> util::Result<()> {
    // Only one window: bring an open one to the front instead.
    unsafe {
        if let Ok(h) = FindWindowW(w!("Window Class"), w!("Clutch")) && !h.is_invalid() {
            if IsIconic(h).as_bool() { let _ = ShowWindow(h, SW_RESTORE); }
            let _ = SetForegroundWindow(h);
            return Ok(());
        }
    }
    let icon = IconData { rgba: tray::icon_rgba(64, [255, 125, 77]), width: 64, height: 64 };
    let viewport = ViewportBuilder::default().with_inner_size([1080.0, 720.0]).with_min_inner_size([840.0, 480.0]).with_icon(icon);
    let opts = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native("Clutch", opts, Box::new(|cc| { tint_title_bar(cc); Ok(Box::new(App::new(cc))) })).map_err(|e| e.to_string())?;
    if RESTART.load(std::sync::atomic::Ordering::Relaxed) { tray::spawn("--ui") }
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn map_bans() {
        let all = super::siege::load().maps;
        let offered: Vec<_> = all.iter().filter(|m| ["Bank", "Lair", "Villa"].contains(&m.name.as_str())).collect();
        let ban = |avoid: &[&str]| super::map_to_ban(&offered, &avoid.iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap().0.name.clone();
        assert_eq!((ban(&["Oregon"]), ban(&["Bank"])), ("Lair".into(), "Bank".into()));
    }

    #[test]
    fn day_names() {
        let d = |s| super::day_name(s, "2027-01-31");
        assert_eq!([d("2027-01-31"), d("2027-01-05"), d("2026-12-30"), d("odd")], ["Today", "5 January", "30 December 2026", "odd"]);
    }
}
