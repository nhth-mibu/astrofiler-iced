//! Desktop GUI (Iced): downloads from smart telescopes into a local folder
//! and hands finished folders to the web version, which keeps the catalogue.

use crate::batch;
use crate::config::Config;
use crate::logging;
use crate::progress::{JobState, Progress};
use crate::telescope::{self, Found, Link, RemoteFile};
use crate::util;
use anyhow::Result;
use iced::futures::channel::oneshot;
use iced::keyboard::{self, Modifiers};
use iced::widget::{
    button, center, checkbox, column, container, opaque, pick_list, progress_bar, row, rule,
    scrollable, space, stack, table, text, text_input, tooltip, Column,
};
use iced::{
    event, window, Alignment, Color, Element, Event, Font, Length, Subscription, Task, Theme,
};
use std::cmp::Ordering as CmpOrdering;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};
use style::Look;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

const BASE_SIZE: iced::Size = iced::Size::new(1400.0, 880.0);
const ORANGE: Color = Color::from_rgb(230.0 / 255.0, 150.0 / 255.0, 60.0 / 255.0);
const LOG_RED: Color = Color::from_rgb(230.0 / 255.0, 90.0 / 255.0, 90.0 / 255.0);
const LOG_AMBER: Color = Color::from_rgb(230.0 / 255.0, 170.0 / 255.0, 60.0 / 255.0);

mod style;

pub fn run(cfg: Config) -> Result<()> {
    let mut win = window::Settings {
        size: BASE_SIZE,
        min_size: Some(iced::Size::new(900.0, 600.0)),
        icon: window::icon::from_file_data(include_bytes!("../../assets/astrofiler.png"), None)
            .ok(),
        ..Default::default()
    };
    // The app id ties the window to astrofiler.desktop on Wayland.
    #[cfg(target_os = "linux")]
    {
        win.platform_specific.application_id = "astrofiler".into();
    }
    #[cfg(not(target_os = "linux"))]
    let _ = &mut win;

    iced::application(move || App::new(cfg.clone()), App::update, App::view)
        .title(|_: &App| concat!("AstroFiler ", env!("CARGO_PKG_VERSION")).to_string())
        .window(win)
        .exit_on_close_request(false)
        .subscription(App::subscription)
        .theme(App::theme)
        .scale_factor(App::scale)
        .run()
        .map_err(|e| anyhow::anyhow!("GUI error: {e}"))
}

/// Run blocking work on its own thread and await its result.
fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> impl Future<Output = Option<T>> {
    let (tx, rx) = oneshot::channel();
    std::thread::spawn(move || {
        tx.send(work()).ok();
    });
    async move { rx.await.ok() }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tab {
    Telescopes,
    Inbox,
    Config,
    Log,
}

const TABS: &[(Tab, &str)] = &[
    (Tab::Telescopes, "Telescopes"),
    (Tab::Inbox, "Send to inbox"),
    (Tab::Config, "Settings"),
    (Tab::Log, "Log"),
];

/// The task that moves folders to the inbox; the web version opens when it
/// has finished.
const MOVE_TO_INBOX: &str = "Move to inbox";
const SCAN_TELESCOPE: &str = "Scanning telescope";
const EJECT_TELESCOPE: &str = "Ejecting telescope";

/// Folder fields that have a Browse… button.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathField {
    Usb,
    Dest,
    CfgSource,
    CfgInbox,
}

/// The interface-size choices offered in Settings.
#[derive(Debug, Clone, PartialEq)]
struct ScaleChoice {
    value: &'static str,
    label: String,
}

impl std::fmt::Display for ScaleChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

const SCALES: &[&str] = &["auto", "1", "1.1", "1.25", "1.5", "1.75", "2", "2.5"];

#[derive(Debug, Clone, Copy)]
enum ZoomKey {
    In,
    Out,
    Reset,
}

#[derive(Debug, Clone)]
enum Message {
    Tick,
    Tab(Tab),
    OpenWeb,
    CancelJob(String),
    Modifiers(Modifiers),
    Zoom(ZoomKey),
    AutoZoom(f32),
    CloseRequested(window::Id),
    Confirm(bool),
    Browse(PathField),
    Picked(PathField, Option<String>),
    CfgPath(PathField, String),
    // Telescopes
    PickFound(usize),
    DetectUsb,
    ScanWifi,
    SelectTelescope(usize),
    SetUsb(bool),
    UsbPath(String),
    Host(String),
    Dest(String),
    IncludeStacked(bool),
    DeleteAfter(bool),
    Scan,
    Eject,
    SelectAll,
    SelectNone,
    ExpandAll,
    CollapseAll,
    DownloadSelected,
    DeleteSelected,
    ToggleFolder(usize, bool),
    ToggleFile(usize, bool),
    ExpandFolder(String),
    SortFiles(SortBy),
    // Inbox
    LocalListed(u64, Vec<LocalEntry>),
    LocalAll,
    LocalNone,
    LocalRefresh,
    LocalToggle(PathBuf, bool),
    MoveToInbox,
    // Settings
    ExcludeText(String),
    WebUrl(String),
    UiScale(ScaleChoice),
    SetTheme(&'static str),
    SeestarHost(String),
    SeestarUser(String),
    SeestarPass(String),
    DwarfHost(String),
    CfgIncludeStacked(bool),
    SaveSettings,
    // Log
    ClearLog,
}

struct Job {
    name: String,
    state: Arc<JobState>,
}

/// Something the user must confirm before it happens.
enum Confirm {
    DownloadWithDelete,
    /// Whole telescope folders (remote paths) and single files to delete.
    DeleteFromTelescope {
        folders: Vec<String>,
        files: Vec<RemoteFile>,
    },
    EjectTelescope {
        name: &'static str,
        path: PathBuf,
    },
    QuitDuringJob(window::Id),
}

struct ScopeUi {
    telescope: usize,
    usb: bool,
    host: String,
    usb_path: String,
    /// Written by background tasks; copied into `found` when they finish.
    found_slot: Arc<Mutex<Vec<Found>>>,
    found: Vec<Found>,
    /// Written by background tasks; copied into `files` when they finish.
    files_slot: Arc<Mutex<Vec<RemoteFile>>>,
    files: Vec<RemoteFile>,
    selected: Vec<bool>,
    /// Telescope folders whose files are shown in the list.
    expanded: HashSet<String>,
    /// Folder last ticked, for shift-click ranges.
    anchor: Option<usize>,
    include_stacked: bool,
    delete_after: bool,
    dest: String,
    /// How the file list is ordered.
    sort: FileSort,
}

/// A folder (or loose file) in the download folder.
#[derive(Debug, Clone)]
pub struct LocalEntry {
    path: PathBuf,
    name: String,
    files: usize,
    bytes: u64,
    /// Its name is on the `inbox_exclude` setting; not offered to be moved.
    excluded: bool,
}

pub struct App {
    cfg: Config,
    /// Zoom worked out from the screen for the "auto" interface size.
    auto_zoom: f32,
    /// Ctrl +/- zoom on top of the interface-size setting.
    key_zoom: f32,
    modifiers: Modifiers,
    tab: Tab,
    status: String,
    jobs: Vec<Job>,
    confirm: Option<Confirm>,
    /// A folder dialog is open (only one at a time).
    picking: bool,
    scope: ScopeUi,
    /// What is in the download folder, and which of it is ticked.
    local: Vec<LocalEntry>,
    local_gen: u64,
    local_sel: HashSet<PathBuf>,
    /// Folder `local` was listed from (None = not listed yet).
    local_dir: Option<String>,
    cfg_edit: Config,
    /// Editable text buffer for `cfg_edit.inbox_exclude` so commas/spaces can be typed freely.
    inbox_exclude_text: String,
}

/// The folders of the scanned files, in order, with the indices of their files.
/// What the telescope file list is sorted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortBy {
    Name,
    Date,
}

/// The file list's order: `None` keeps the telescope's own order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct FileSort {
    by: Option<SortBy>,
    desc: bool,
}

impl FileSort {
    /// Clicking a column sorts on it; clicking it again flips the direction.
    fn click(self, by: SortBy) -> Self {
        if self.by == Some(by) {
            FileSort {
                by: Some(by),
                desc: !self.desc,
            }
        } else {
            FileSort {
                by: Some(by),
                // Newest first is the useful start for dates.
                desc: by == SortBy::Date,
            }
        }
    }

    /// The arrow shown next to a column's title.
    fn arrow(self, by: SortBy) -> &'static str {
        match (self.by == Some(by), self.desc) {
            (false, _) => " ↕",
            (true, false) => " ▲",
            (true, true) => " ▼",
        }
    }
}

/// The files grouped by folder, in the order the list shows them.
fn group_files(files: &[RemoteFile], sort: FileSort) -> Vec<(String, Vec<usize>)> {
    let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
    let mut by_dir: HashMap<&str, usize> = HashMap::new();
    for (i, f) in files.iter().enumerate() {
        let dir = f.local_dir.as_str();
        let g = *by_dir.entry(dir).or_insert_with(|| {
            groups.push((dir.to_string(), Vec::new()));
            groups.len() - 1
        });
        groups[g].1.push(i);
    }
    let Some(by) = sort.by else {
        return groups;
    };
    let name_key = |s: &str| s.to_lowercase();
    // Files without a date go last whichever way the list is sorted.
    let date_cmp = |a: Option<SystemTime>, b: Option<SystemTime>| match (a, b) {
        (Some(a), Some(b)) => {
            if sort.desc {
                b.cmp(&a)
            } else {
                a.cmp(&b)
            }
        }
        (Some(_), None) => CmpOrdering::Less,
        (None, Some(_)) => CmpOrdering::Greater,
        (None, None) => CmpOrdering::Equal,
    };
    let dir_order = |o: CmpOrdering| if sort.desc { o.reverse() } else { o };
    for (_, idx) in &mut groups {
        match by {
            SortBy::Name => idx.sort_by(|&a, &b| {
                dir_order(name_key(&files[a].name).cmp(&name_key(&files[b].name)))
            }),
            SortBy::Date => idx.sort_by(|&a, &b| {
                date_cmp(files[a].mtime, files[b].mtime)
                    .then_with(|| name_key(&files[a].name).cmp(&name_key(&files[b].name)))
            }),
        }
    }
    match by {
        SortBy::Name => groups.sort_by(|a, b| dir_order(name_key(&a.0).cmp(&name_key(&b.0)))),
        SortBy::Date => {
            // A folder's date is its newest file's.
            let newest = |idx: &[usize]| idx.iter().filter_map(|&i| files[i].mtime).max();
            groups.sort_by(|a, b| {
                date_cmp(newest(&a.1), newest(&b.1))
                    .then_with(|| name_key(&a.0).cmp(&name_key(&b.0)))
            })
        }
    }
    groups
}

impl App {
    fn new(cfg: Config) -> (Self, Task<Message>) {
        let inbox_exclude_text = cfg.inbox_exclude.join(", ");
        let mut app = App {
            auto_zoom: 1.0,
            key_zoom: 1.0,
            modifiers: Modifiers::default(),
            tab: Tab::Telescopes,
            status: String::new(),
            jobs: Vec::new(),
            confirm: None,
            picking: false,
            scope: ScopeUi {
                telescope: 0,
                usb: true,
                host: telescope::all()[0].default_host(&cfg),
                usb_path: String::new(),
                found_slot: Arc::new(Mutex::new(vec![])),
                found: vec![],
                files_slot: Arc::new(Mutex::new(vec![])),
                files: vec![],
                selected: vec![],
                expanded: HashSet::new(),
                anchor: None,
                sort: FileSort::default(),
                include_stacked: cfg.include_stacked,
                delete_after: false,
                dest: cfg.source.to_string_lossy().into(),
            },
            local: vec![],
            local_gen: 0,
            local_sel: HashSet::new(),
            local_dir: None,
            cfg_edit: cfg.clone(),
            inbox_exclude_text,
            cfg,
        };
        // Offer USB telescopes straight away and automatically scan the first one.
        let usb = telescope::find_usb();
        app.set_found(usb.clone());
        if let Some(f) = usb.first() {
            app.apply_found(f);
            app.start_scan();
        }
        (app, Self::measure_screen())
    }

    /// Work out the "auto" interface size once the window and its monitor are known.
    fn measure_screen() -> Task<Message> {
        window::oldest().then(|id| {
            let Some(id) = id else { return Task::none() };
            window::monitor_size(id).then(move |monitor| {
                window::scale_factor(id).map(move |native| {
                    let Some(monitor) = monitor else {
                        return Message::AutoZoom(1.0);
                    };
                    let physical_height = monitor.height * native;
                    let wanted = ((physical_height / 1440.0) * 4.0).round() / 4.0;
                    let zoom = (wanted.max(native) / native).clamp(1.0, 3.0);
                    log::info!(
                        "screen {:.0}px high, desktop scaling {:.0}%: auto interface size {:.0}%",
                        physical_height,
                        native * 100.0,
                        zoom * 100.0
                    );
                    Message::AutoZoom(zoom)
                })
            })
        })
    }

    fn setting_zoom(&self) -> f32 {
        match self.cfg_edit.ui_scale.parse::<f32>() {
            Ok(z) => z.clamp(0.75, 3.0),
            Err(_) => self.auto_zoom,
        }
    }

    fn scale(&self) -> f32 {
        (self.setting_zoom() * self.key_zoom).clamp(0.5, 4.0)
    }

    fn theme(&self) -> Theme {
        // The settings tab's choice, so picking a theme previews it at once.
        Look::find(&self.cfg_edit.theme).theme()
    }

    fn subscription(&self) -> Subscription<Message> {
        let events = event::listen_with(|event, status, _id| match event {
            Event::Keyboard(keyboard::Event::ModifiersChanged(m)) => Some(Message::Modifiers(m)),
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: keyboard::Key::Character(c),
                modifiers,
                ..
            }) if modifiers.command() && status == event::Status::Ignored => match c.as_str() {
                "+" | "=" => Some(Message::Zoom(ZoomKey::In)),
                "-" => Some(Message::Zoom(ZoomKey::Out)),
                "0" => Some(Message::Zoom(ZoomKey::Reset)),
                _ => None,
            },
            _ => None,
        });
        let mut subs = vec![
            events,
            window::close_requests().map(Message::CloseRequested),
        ];
        if !self.jobs.is_empty() {
            subs.push(iced::time::every(Duration::from_millis(100)).map(|_| Message::Tick));
        }
        Subscription::batch(subs)
    }

    fn set_found(&mut self, found: Vec<Found>) {
        *lock(&self.scope.found_slot) = found.clone();
        self.scope.found = found;
    }

    fn clear_files(&mut self) {
        lock(&self.scope.files_slot).clear();
        self.scope.files.clear();
        self.scope.selected.clear();
        self.scope.expanded.clear();
        self.scope.anchor = None;
    }

    /// Run a task on a background thread.
    fn spawn<F>(&mut self, name: &str, work: F)
    where
        F: FnOnce(&Config, &JobState) -> Result<String> + Send + 'static,
    {
        if self.jobs.iter().any(|j| j.name == name) {
            self.status = format!("{name} is already running");
            return;
        }
        let state = Arc::new(JobState::default());
        let st = state.clone();
        let cfg = self.cfg.clone();
        let label = name.to_string();
        std::thread::spawn(move || {
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&cfg, &st)))
                .unwrap_or_else(|panic| {
                    let msg = panic
                        .downcast_ref::<String>()
                        .cloned()
                        .or_else(|| panic.downcast_ref::<&str>().map(|s| s.to_string()))
                        .unwrap_or_else(|| "unknown error".into());
                    Err(anyhow::anyhow!("internal error (please report): {msg}"))
                });
            if let Err(e) = &r {
                log::error!("{label}: {e:#}");
            }
            st.finish(r.map_err(|e| format!("{e:#}")));
        });
        self.jobs.push(Job {
            name: name.to_string(),
            state,
        });
    }

    fn poll_jobs(&mut self) -> Task<Message> {
        let (finished, running): (Vec<Job>, Vec<Job>) = std::mem::take(&mut self.jobs)
            .into_iter()
            .partition(|j| j.state.done.load(Ordering::SeqCst));
        self.jobs = running;
        let mut task = Task::none();
        for job in finished {
            let result = lock(&job.state.result).take();
            let ok = matches!(result, Some(Ok(_)));
            self.status = match result {
                Some(Ok(msg)) => format!("{}: {msg}", job.name),
                Some(Err(e)) => format!("{} failed: {e}", job.name),
                None => String::new(),
            };
            // Background tasks leave their results in the shared slots.
            self.scope.found = lock(&self.scope.found_slot).clone();
            self.scope.files = lock(&self.scope.files_slot).clone();
            if job.name.ends_with(" telescope") {
                self.scope.selected = vec![false; self.scope.files.len()];
                self.scope.anchor = None;
            }
            if job.name == EJECT_TELESCOPE && ok {
                self.scope.usb_path.clear();
                self.scope.expanded.clear();
            }
            // Downloads and moves change what is in the download folder.
            self.local_dir = None;
            if job.name == MOVE_TO_INBOX && ok {
                self.local_sel.clear();
                // The files are in the inbox: on to loading them.
                self.open_web("/load");
            }
        }
        if self.scope.selected.len() != self.scope.files.len() {
            self.scope.selected = vec![false; self.scope.files.len()];
        }
        if self.tab == Tab::Inbox && self.local_dir.is_none() {
            task = self.list_local();
        }
        task
    }

    /// Open a page of the web version in the browser.
    fn open_web(&mut self, page: &str) {
        let base = self.cfg.web_url.trim().trim_end_matches('/');
        if base.is_empty() {
            self.status = format!(
                "{} Set the web version's address in Settings to open it from here.",
                self.status
            )
            .trim()
            .to_string();
            return;
        }
        let url = if base.contains("://") {
            format!("{base}{page}")
        } else {
            format!("http://{base}{page}")
        };
        let lower = url.to_ascii_lowercase();
        if !(lower.starts_with("http://") || lower.starts_with("https://"))
            || url.chars().any(|c| c.is_control())
        {
            self.status = format!("Refusing to open invalid web URL: {url}");
            return;
        }
        if let Err(e) = util::open_external("", Path::new(&url)) {
            self.status = format!("Could not open {url}: {e:#}");
        }
    }

    /// Show a folder dialog without blocking the window.
    fn browse(&mut self, field: PathField) -> Task<Message> {
        if self.picking {
            return Task::none();
        }
        let start = match field {
            PathField::Usb => self.scope.usb_path.clone(),
            PathField::Dest => self.scope.dest.clone(),
            PathField::CfgSource => self.cfg_edit.source.to_string_lossy().into(),
            PathField::CfgInbox => self.cfg_edit.inbox.to_string_lossy().into(),
        };
        self.picking = true;
        let mut dialog = rfd::AsyncFileDialog::new();
        if Path::new(&start).is_dir() {
            dialog = dialog.set_directory(&start);
        }
        Task::perform(
            blocking(move || {
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .ok()
                    .and_then(|rt| rt.block_on(dialog.pick_folder()))
                    .map(|h| {
                        // A folder picked through GNOME's network view is read
                        // through the kernel mount of the share, if there is one.
                        util::prefer_kernel_mount(h.path())
                            .to_string_lossy()
                            .into_owned()
                    })
            }),
            move |chosen| Message::Picked(field, chosen.flatten()),
        )
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::Tick => return self.poll_jobs(),
            Message::Tab(tab) => {
                self.tab = tab;
                if tab == Tab::Inbox && self.local_dir.as_deref() != Some(self.scope.dest.as_str())
                {
                    return self.list_local();
                }
            }
            Message::OpenWeb => {
                self.status.clear();
                self.open_web("/");
            }
            Message::CancelJob(name) => {
                if let Some(j) = self.jobs.iter().find(|j| j.name == name) {
                    j.state.cancel.store(true, Ordering::SeqCst);
                }
            }
            Message::Modifiers(m) => self.modifiers = m,
            Message::Zoom(k) => {
                self.key_zoom = match k {
                    ZoomKey::In => (self.key_zoom * 1.1).min(3.0),
                    ZoomKey::Out => (self.key_zoom / 1.1).max(0.3),
                    ZoomKey::Reset => 1.0,
                }
            }
            Message::AutoZoom(z) => {
                let first = (self.auto_zoom - z).abs() > f32::EPSILON;
                self.auto_zoom = z;
                let zoom = self.setting_zoom();
                if first && zoom > 1.0 {
                    // Grow the window with the interface, within the screen.
                    return window::oldest().then(move |id| match id {
                        Some(id) => window::monitor_size(id).then(move |m| {
                            let mut w = BASE_SIZE.width * zoom;
                            let mut h = BASE_SIZE.height * zoom;
                            if let Some(m) = m {
                                w = w.min(m.width * 0.9);
                                h = h.min(m.height * 0.9);
                            }
                            window::resize(id, iced::Size::new(w, h))
                        }),
                        None => Task::none(),
                    });
                }
            }
            Message::CloseRequested(id) => {
                if self.jobs.is_empty() {
                    return window::close(id);
                }
                self.confirm = Some(Confirm::QuitDuringJob(id));
            }
            Message::Confirm(yes) => {
                let Some(c) = self.confirm.take() else {
                    return Task::none();
                };
                if yes {
                    match c {
                        Confirm::DownloadWithDelete => self.start_download(true),
                        Confirm::DeleteFromTelescope { folders, files } => {
                            self.start_delete(folders, files)
                        }
                        Confirm::EjectTelescope { name, path } => self.start_eject(name, path),
                        Confirm::QuitDuringJob(id) => {
                            for job in &self.jobs {
                                job.state.cancel.store(true, Ordering::SeqCst);
                            }
                            return window::close(id);
                        }
                    }
                }
            }
            Message::Browse(field) => return self.browse(field),
            Message::CfgPath(field, s) => match field {
                PathField::CfgSource => self.cfg_edit.source = PathBuf::from(s),
                PathField::CfgInbox => self.cfg_edit.inbox = PathBuf::from(s),
                _ => {}
            },
            Message::Picked(field, chosen) => {
                self.picking = false;
                let Some(p) = chosen else { return Task::none() };
                match field {
                    PathField::Usb => {
                        if let Some(found) = telescope::identify_usb(Path::new(&p)) {
                            self.apply_found(&found);
                            self.start_scan();
                        } else {
                            self.scope.usb_path = p;
                        }
                    }
                    PathField::Dest => self.scope.dest = p,
                    PathField::CfgSource => self.cfg_edit.source = PathBuf::from(p),
                    PathField::CfgInbox => self.cfg_edit.inbox = PathBuf::from(p),
                }
            }

            // ---------------------------------------------------- Telescopes
            Message::PickFound(i) => {
                if let Some(f) = self.scope.found.get(i).cloned() {
                    self.apply_found(&f);
                    self.start_scan();
                }
            }
            Message::DetectUsb => {
                let prev = self.scope.found.clone();
                let usb = telescope::find_usb();
                self.set_found(usb.clone());
                if let Some(chosen) = pick_detected_usb(&prev, &usb, &self.scope.usb_path) {
                    let chosen = chosen.clone();
                    self.apply_found(&chosen);
                    self.start_scan();
                } else {
                    self.status = "No USB telescope found".into();
                    if self.scope.usb
                        && !self.scope.usb_path.is_empty()
                        && !Path::new(&self.scope.usb_path).is_dir()
                    {
                        self.scope.usb_path.clear();
                        self.clear_files();
                    }
                }
            }
            Message::ScanWifi => {
                let slot = self.scope.found_slot.clone();
                self.spawn("Network scan", move |cfg, p| {
                    let mut all = telescope::find_usb();
                    for t in telescope::all() {
                        all.extend(telescope::find_network(cfg, *t, p));
                    }
                    let n = all.len();
                    *lock(&slot) = all;
                    Ok(format!("{n} telescope(s) found"))
                });
            }
            Message::SelectTelescope(i) => {
                let scopes = telescope::all();
                let Some(t) = scopes.get(i) else {
                    return Task::none();
                };
                self.scope.telescope = i;
                self.scope.host = t.default_host(&self.cfg);
                if self.scope.usb {
                    if let Some(f) = self
                        .scope
                        .found
                        .iter()
                        .find(|f| f.telescope.id() == t.id() && matches!(f.link, Link::Usb(_)))
                        .cloned()
                    {
                        self.apply_found(&f);
                        self.start_scan();
                    }
                }
            }
            Message::SetUsb(usb) => self.scope.usb = usb,
            Message::UsbPath(s) => self.scope.usb_path = s,
            Message::Host(s) => self.scope.host = s,
            Message::Dest(s) => self.scope.dest = s,
            Message::IncludeStacked(b) => self.scope.include_stacked = b,
            Message::DeleteAfter(b) => self.scope.delete_after = b,
            Message::Scan => self.start_scan(),
            Message::Eject => {
                let usb = self.scope.usb_path.trim();
                if !usb.is_empty() && !self.scope_busy() {
                    self.confirm = Some(Confirm::EjectTelescope {
                        name: self.current_telescope().name(),
                        path: PathBuf::from(usb),
                    });
                }
            }
            Message::SelectAll => self.scope.selected.iter_mut().for_each(|s| *s = true),
            Message::SelectNone => self.scope.selected.iter_mut().for_each(|s| *s = false),
            Message::ExpandAll => {
                self.scope.expanded = group_files(&self.scope.files, self.scope.sort)
                    .into_iter()
                    .map(|(d, _)| d)
                    .collect();
            }
            Message::CollapseAll => self.scope.expanded.clear(),
            Message::DownloadSelected => {
                if self.scope.selected.iter().any(|s| *s) {
                    if self.scope.delete_after {
                        self.confirm = Some(Confirm::DownloadWithDelete);
                    } else {
                        self.start_download(false);
                    }
                }
            }
            Message::DeleteSelected => {
                // Only delete a whole folder (including previews) when stacked
                // results are also shown; otherwise unlisted stacked files in
                // that folder would be deleted with it.
                let files = &self.scope.files;
                let mut folders = Vec::new();
                let mut single = Vec::new();
                for (_, idx) in group_files(files, self.scope.sort) {
                    let picked: Vec<usize> = idx
                        .iter()
                        .copied()
                        .filter(|&i| self.scope.selected[i])
                        .collect();
                    let dir = files[idx[0]].path.rsplit_once('/').map(|(d, _)| d);
                    match dir {
                        Some(d) if self.scope.include_stacked && picked.len() == idx.len() => {
                            folders.push(d.to_string())
                        }
                        _ => single.extend(picked.into_iter().map(|i| files[i].clone())),
                    }
                }
                if !folders.is_empty() || !single.is_empty() {
                    self.confirm = Some(Confirm::DeleteFromTelescope {
                        folders,
                        files: single,
                    });
                }
            }
            Message::ToggleFolder(g, on) => {
                let groups = group_files(&self.scope.files, self.scope.sort);
                if g < groups.len() {
                    let range = match self.scope.anchor {
                        Some(a) if self.modifiers.shift() => {
                            let a = a.min(groups.len() - 1);
                            a.min(g)..=a.max(g)
                        }
                        _ => g..=g,
                    };
                    for (_, idx) in &groups[range] {
                        for &i in idx {
                            self.scope.selected[i] = on;
                        }
                    }
                    self.scope.anchor = Some(g);
                }
            }
            Message::ToggleFile(i, on) => {
                if let Some(s) = self.scope.selected.get_mut(i) {
                    *s = on;
                }
            }
            Message::SortFiles(by) => {
                self.scope.sort = self.scope.sort.click(by);
                // Folder positions change, so a shift-click range would be wrong.
                self.scope.anchor = None;
            }
            Message::ExpandFolder(dir) => {
                if !self.scope.expanded.remove(&dir) {
                    self.scope.expanded.insert(dir);
                }
            }

            // ---------------------------------------------------- Inbox
            Message::LocalListed(gen, entries) => {
                if gen == self.local_gen {
                    self.local = entries;
                    let local = &self.local;
                    self.local_sel
                        .retain(|p| local.iter().any(|e| &e.path == p && !e.excluded));
                }
            }
            Message::LocalAll => {
                self.local_sel = self
                    .local
                    .iter()
                    .filter(|e| !e.excluded)
                    .map(|e| e.path.clone())
                    .collect();
            }
            Message::LocalNone => self.local_sel.clear(),
            Message::LocalRefresh => return self.list_local(),
            Message::LocalToggle(p, on) => {
                if on {
                    self.local_sel.insert(p);
                } else {
                    self.local_sel.remove(&p);
                }
            }
            Message::MoveToInbox => {
                let picked: Vec<PathBuf> = self
                    .local
                    .iter()
                    .filter(|e| self.local_sel.contains(&e.path))
                    .map(|e| e.path.clone())
                    .collect();
                if !picked.is_empty() && !self.cfg.inbox.as_os_str().is_empty() {
                    self.spawn(MOVE_TO_INBOX, move |cfg, p| {
                        let r = batch::move_to_inbox(&picked, &cfg.inbox, &cfg.inbox_exclude, p)?;
                        for f in &r.excluded {
                            log::warn!("Not moved: {} (excluded in Settings)", f.display());
                        }
                        for f in &r.skipped {
                            log::warn!("Not moved: {} (the inbox already has it)", f.display());
                        }
                        for (f, e) in &r.errors {
                            log::warn!("Not moved: {} ({e})", f.display());
                        }
                        Ok(r.summary())
                    });
                }
            }

            // ---------------------------------------------------- Settings
            Message::ExcludeText(s) => {
                self.cfg_edit.inbox_exclude = s
                    .split(',')
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty())
                    .collect();
                self.inbox_exclude_text = s;
            }
            Message::WebUrl(s) => self.cfg_edit.web_url = s,
            Message::UiScale(c) => {
                self.cfg_edit.ui_scale = c.value.to_string();
                self.key_zoom = 1.0;
            }
            Message::SetTheme(t) => self.cfg_edit.theme = t.to_string(),
            Message::SeestarHost(s) => self.cfg_edit.seestar_host = s,
            Message::SeestarUser(s) => self.cfg_edit.seestar_username = s,
            Message::SeestarPass(s) => self.cfg_edit.seestar_password = s,
            Message::DwarfHost(s) => self.cfg_edit.dwarf_host = s,
            Message::CfgIncludeStacked(b) => self.cfg_edit.include_stacked = b,
            Message::SaveSettings => match self.cfg_edit.save() {
                Ok(()) => {
                    // The download folder follows the setting unless it was changed by hand.
                    if self.scope.dest == self.cfg.source.to_string_lossy() {
                        self.scope.dest = self.cfg_edit.source.to_string_lossy().into();
                    }
                    self.cfg = self.cfg_edit.clone();
                    self.inbox_exclude_text = self.cfg.inbox_exclude.join(", ");
                    // The excludes may have changed: list the download folder anew.
                    self.local_dir = None;
                    self.scope.include_stacked = self.cfg.include_stacked;
                    self.status = "Settings saved".into();
                }
                Err(e) => self.status = format!("Could not save settings: {e:#}"),
            },
            Message::ClearLog => logging::clear(),
        }
        Task::none()
    }

    // ------------------------------------------------------------ Telescopes

    fn current_telescope(&self) -> &'static dyn telescope::Telescope {
        let scopes = telescope::all();
        scopes[self.scope.telescope.min(scopes.len() - 1)]
    }

    fn scope_busy(&self) -> bool {
        self.jobs.iter().any(|j| j.name.ends_with(" telescope"))
    }

    fn current_link(&self) -> Link {
        if self.scope.usb {
            Link::Usb(PathBuf::from(self.scope.usb_path.trim()))
        } else {
            Link::Network(self.scope.host.clone())
        }
    }

    fn apply_found(&mut self, f: &Found) {
        self.scope.telescope = telescope::all()
            .iter()
            .position(|t| t.id() == f.telescope.id())
            .unwrap_or(0);
        match &f.link {
            Link::Usb(p) => {
                self.scope.usb = true;
                self.scope.usb_path = p.to_string_lossy().into();
                self.scope.host = f.telescope.default_host(&self.cfg);
            }
            Link::Network(h) => {
                self.scope.usb = false;
                self.scope.host = h.clone();
            }
        }
    }

    fn start_scan(&mut self) {
        if self.scope.usb {
            let trimmed = self.scope.usb_path.trim().to_string();
            if trimmed.is_empty() {
                self.status = "Select or detect a USB telescope drive first".into();
                return;
            }
            self.scope.usb_path = trimmed.clone();
            if let Some(found) = telescope::identify_usb(Path::new(&trimmed)) {
                self.apply_found(&found);
            }
        }
        if self.jobs.iter().any(|j| j.name == SCAN_TELESCOPE) {
            self.status = format!("{SCAN_TELESCOPE} is already running");
            return;
        }
        self.clear_files();

        let t = self.current_telescope();
        let link = self.current_link();
        let slot = self.scope.files_slot.clone();
        let stacked = self.scope.include_stacked;
        self.spawn(SCAN_TELESCOPE, move |cfg, p| {
            p.update(0, 0, &format!("Connecting to {} ({link})…", t.name()));
            let mut s = telescope::connect(cfg, t, &link)?;
            let files = s.scan(stacked)?;
            let n = files.len();
            let size: u64 = files.iter().map(|f| f.size).sum();
            *lock(&slot) = files;
            Ok(format!("{n} files ({})", util::human_size(size)))
        });
    }

    fn start_eject(&mut self, name: &'static str, path: PathBuf) {
        let files_slot = self.scope.files_slot.clone();
        let found_slot = self.scope.found_slot.clone();
        self.spawn(EJECT_TELESCOPE, move |_cfg, p| {
            p.update(0, 0, &format!("Ejecting {name} ({})…", path.display()));
            telescope::eject_usb(&path)?;
            lock(&files_slot).clear();
            *lock(&found_slot) = telescope::find_usb();
            Ok(format!(
                "{name} ({}) ejected — safe to unplug",
                path.display()
            ))
        });
    }

    fn start_download(&mut self, delete: bool) {
        let files: Vec<RemoteFile> = self
            .scope
            .files
            .iter()
            .zip(&self.scope.selected)
            .filter(|(_, s)| **s)
            .map(|(f, _)| f.clone())
            .collect();
        let t = self.current_telescope();
        let link = if self.scope.usb {
            Link::Usb(PathBuf::from(&self.scope.usb_path))
        } else {
            Link::Network(self.scope.host.clone())
        };
        let dest = PathBuf::from(&self.scope.dest);
        let slot = self.scope.files_slot.clone();
        let stacked = self.scope.include_stacked;
        self.spawn("Downloading from telescope", move |cfg, p| {
            let mut s = telescope::connect(cfg, t, &link)?;
            let r = s.download(&files, &dest, delete, p)?;
            for (path, e) in &r.failed {
                log::warn!("{path}: {e}");
            }
            // Rescan so the list reflects what is left on the telescope.
            if let Ok(left) = s.scan(stacked) {
                *lock(&slot) = left;
            }
            Ok(r.summary())
        });
    }

    fn start_delete(&mut self, folders: Vec<String>, files: Vec<RemoteFile>) {
        let t = self.current_telescope();
        let link = if self.scope.usb {
            Link::Usb(PathBuf::from(&self.scope.usb_path))
        } else {
            Link::Network(self.scope.host.clone())
        };
        let stacked = self.scope.include_stacked;
        let slot = self.scope.files_slot.clone();
        self.spawn("Deleting from telescope", move |cfg, p| {
            let mut s = telescope::connect(cfg, t, &link)?;
            let r = s.delete(&folders, &files, p);
            for (path, e) in &r.failed {
                log::warn!("{path}: {e}");
            }
            // Rescan so the list reflects what is left on the telescope.
            if let Ok(left) = s.scan(stacked) {
                *lock(&slot) = left;
            }
            Ok(r.summary())
        });
    }

    // ------------------------------------------------------------ Inbox

    /// List the download folder in the background.
    fn list_local(&mut self) -> Task<Message> {
        let dir = self.scope.dest.clone();
        self.local_dir = Some(dir.clone());
        self.local_gen += 1;
        let gen = self.local_gen;
        let exclude = self.cfg.inbox_exclude.clone();
        Task::perform(
            blocking(move || list_folder(&dir, &exclude)),
            move |entries| Message::LocalListed(gen, entries.unwrap_or_default()),
        )
    }

    // ------------------------------------------------------------ View

    fn view(&self) -> Element<'_, Message> {
        let mut tabs = row![
            text("AstroFiler").size(22).font(Font {
                weight: iced::font::Weight::Bold,
                ..Font::DEFAULT
            }),
            weak(concat!("v", env!("CARGO_PKG_VERSION"))),
            rule::vertical(1),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .height(32);
        for (tab, label) in TABS {
            tabs = tabs.push(
                button(*label)
                    .padding([6, 16])
                    .style(style::tab(self.tab == *tab))
                    .on_press(Message::Tab(*tab)),
            );
        }
        tabs = tabs.push(rule::vertical(1)).push(tip(
            button("Open web version")
                .style(style::tonal)
                .on_press(Message::OpenWeb),
            "The catalogue, in your browser",
        ));

        let body: Element<'_, Message> = match self.tab {
            Tab::Telescopes => self.telescopes_tab(),
            Tab::Inbox => self.inbox_tab(),
            Tab::Config => scrollable(self.config_tab()).height(Length::Fill).into(),
            Tab::Log => log_tab(),
        };

        let mut status = Column::new().spacing(4);
        for job in &self.jobs {
            let (done, total, msg) = job.state.snapshot();
            status = status.push(job_status_row(&job.name, done, total, msg));
        }
        if self.jobs.is_empty() {
            status = status.push(text(self.status.clone()));
        }

        let page = column![
            container(
                container(tabs)
                    .padding([6, 12])
                    .width(Length::Fill)
                    .style(style::header)
            )
            .padding([8, 10]),
            container(body)
                .padding(10)
                .width(Length::Fill)
                .height(Length::Fill),
            rule::horizontal(1),
            container(status).padding([4, 10]).width(Length::Fill),
        ];

        match &self.confirm {
            Some(c) => stack![page, self.dialog(c)].into(),
            None => page.into(),
        }
    }

    fn dialog<'a>(&self, confirm: &Confirm) -> Element<'a, Message> {
        let msg = match confirm {
            Confirm::DownloadWithDelete => "Files will be DELETED from the telescope once they are downloaded completely. Continue?".to_string(),
            Confirm::DeleteFromTelescope { folders, files } => {
                let mut what = Vec::new();
                if !folders.is_empty() {
                    what.push(format!(
                        "{} folder(s) with everything in them (previews, thumbnails and files not listed here)",
                        folders.len()
                    ));
                }
                if !files.is_empty() {
                    what.push(format!("{} file(s)", files.len()));
                }
                format!(
                    "Permanently DELETE {} from the telescope WITHOUT downloading? This cannot be undone.",
                    what.join(" and ")
                )
            }
            Confirm::EjectTelescope { name, path } => format!(
                "Safely eject {name} ({})? Make sure you are finished with the telescope.",
                path.display()
            ),
            Confirm::QuitDuringJob(_) => "A task is still running. Quit anyway? Work finished so far is kept.".to_string(),
        };
        let card = container(
            column![
                text("Please confirm").size(18),
                text(msg),
                row![
                    button("Yes")
                        .style(style::danger)
                        .on_press(Message::Confirm(true)),
                    button("Cancel")
                        .style(style::tonal)
                        .on_press(Message::Confirm(false)),
                ]
                .spacing(8),
            ]
            .spacing(12),
        )
        .padding(16)
        .max_width(520)
        .style(style::card);
        opaque(center(card).style(|_| container::background(Color::from_rgba(0.0, 0.0, 0.0, 0.5))))
    }

    fn telescopes_tab(&self) -> Element<'_, Message> {
        let scopes = telescope::all();
        let mut page = column![
            text("Download from a smart telescope").size(20),
            text("FITS files and DWARF session info (shotsInfo.json) are transferred — the telescope's JPG/PNG previews and thumbnails are skipped. They are saved in the telescope's own folders."),
        ]
        .spacing(8);

        let active_id = self.current_telescope().id();
        let active_link = self.current_link();
        let mut detected = row![text("Detected:")]
            .spacing(6)
            .align_y(Alignment::Center);
        if self.scope.found.is_empty() {
            detected = detected.push(weak("nothing yet"));
        }
        for (i, f) in self.scope.found.iter().enumerate() {
            let active = f.telescope.id() == active_id && f.link == active_link;
            detected = detected.push(toggle(f.label.clone(), active, Message::PickFound(i)));
        }
        detected = detected
            .push(
                button("Detect USB")
                    .style(style::tonal)
                    .on_press(Message::DetectUsb),
            )
            .push(
                button("Scan Wi-Fi")
                    .style(style::tonal)
                    .on_press(Message::ScanWifi),
            );
        page = page.push(detected.wrap()).push(rule::horizontal(1));

        let mut kinds = row![].spacing(4);
        for (i, t) in scopes.iter().enumerate() {
            kinds = kinds.push(toggle(
                t.name(),
                self.scope.telescope == i,
                Message::SelectTelescope(i),
            ));
        }
        let mut form = column![
            form_row("Telescope", kinds),
            form_row(
                "Connection",
                row![
                    toggle("Wi-Fi", !self.scope.usb, Message::SetUsb(false)),
                    toggle("USB-C", self.scope.usb, Message::SetUsb(true)),
                ]
                .spacing(4),
            ),
        ]
        .spacing(8);
        form = if self.scope.usb {
            form.push(form_row(
                "Telescope drive",
                row![
                    input_field("", &self.scope.usb_path)
                        .on_input(Message::UsbPath)
                        .width(360),
                    self.browse_button(PathField::Usb),
                ]
                .spacing(6),
            ))
        } else {
            form.push(form_row(
                "Host / IP",
                input_field("", &self.scope.host)
                    .on_input(Message::Host)
                    .width(220),
            ))
        };
        form = form
            .push(form_row(
                "Download to",
                row![
                    input_field("", &self.scope.dest)
                        .on_input(Message::Dest)
                        .width(360),
                    self.browse_button(PathField::Dest),
                ]
                .spacing(6),
            ))
            .push(form_row(
                "Options",
                column![
                    checkbox(self.scope.include_stacked)
                        .label("Include the telescope's own stacked results")
                        .on_toggle(Message::IncludeStacked),
                    checkbox(self.scope.delete_after)
                        .label("Delete from telescope after download")
                        .on_toggle(Message::DeleteAfter)
                        .style(|theme, status| checkbox::Style {
                            text_color: Some(ORANGE),
                            ..checkbox::primary(theme, status)
                        }),
                ]
                .spacing(6),
            ));
        page = page.push(form);

        let mut actions = row![button("Connect & list files")
            .style(style::primary)
            .on_press(Message::Scan)]
        .spacing(8);
        if self.scope.usb {
            let busy = self.scope_busy();
            let can_eject = !busy && !self.scope.usb_path.trim().is_empty();
            let hint = if busy {
                "Wait for the running telescope task to finish first"
            } else if can_eject {
                "Safely unmount and eject the USB telescope drive"
            } else {
                "Select or detect a USB telescope drive first"
            };
            actions = actions.push(tip(
                button("Eject telescope")
                    .style(style::tonal)
                    .on_press_maybe(can_eject.then_some(Message::Eject)),
                hint,
            ));
        }
        page = page.push(actions);

        let files = &self.scope.files;
        if files.is_empty() || self.scope.selected.len() != files.len() {
            return page.into();
        }
        page = page.push(rule::horizontal(1));

        // One row per folder, as laid out on the telescope; its files are
        // listed underneath when expanded.
        let groups = group_files(files, self.scope.sort);
        let selected = &self.scope.selected;
        let sel_n = selected.iter().filter(|s| **s).count();
        let sel_folders = groups
            .iter()
            .filter(|(_, idx)| idx.iter().any(|&i| selected[i]))
            .count();
        let sel_size: u64 = files
            .iter()
            .zip(selected)
            .filter(|(_, s)| **s)
            .map(|(f, _)| f.size)
            .sum();
        let any = sel_n > 0;
        page = page.push(
            row![
                text(format!(
                    "{sel_folders} of {} folders, {sel_n} of {} files selected ({})",
                    groups.len(),
                    files.len(),
                    util::human_size(sel_size)
                )),
                button("All")
                    .style(style::tonal)
                    .on_press(Message::SelectAll),
                button("None")
                    .style(style::tonal)
                    .on_press(Message::SelectNone),
                button("Expand all")
                    .style(style::tonal)
                    .on_press(Message::ExpandAll),
                button("Collapse all")
                    .style(style::tonal)
                    .on_press(Message::CollapseAll),
                button("Download selected")
                    .style(style::primary)
                    .on_press_maybe(any.then_some(Message::DownloadSelected)),
                tip(
                    button("Delete selected")
                        .style(style::danger)
                        .on_press_maybe(any.then_some(Message::DeleteSelected)),
                    "Delete from the telescope without downloading",
                ),
                weak("Shift-click a folder's checkbox to tick a range. Click Folder / file or Date to sort."),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .wrap(),
        );

        let mut rows: Vec<ScopeRow> = Vec::new();
        for (g, (dir, idx)) in groups.iter().enumerate() {
            let n_sel = idx.iter().filter(|&&i| selected[i]).count();
            let mut dates: Vec<_> = idx.iter().filter_map(|&i| files[i].mtime).collect();
            dates.sort();
            let date = match (dates.first(), dates.last()) {
                (Some(&first), Some(&last)) if first != last => format!(
                    "{} – {}",
                    telescope::format_mtime(first),
                    telescope::format_mtime(last)
                ),
                (Some(&only), _) => telescope::format_mtime(only),
                _ => "—".into(),
            };
            let mut kinds: Vec<&str> = Vec::new();
            for &i in idx {
                if !kinds.contains(&files[i].kind) {
                    kinds.push(files[i].kind);
                }
            }
            let open = self.scope.expanded.contains(dir);
            rows.push(ScopeRow {
                kind: RowKind::Folder {
                    group: g,
                    dir: dir.clone(),
                    open,
                    partly: n_sel > 0 && n_sel < idx.len(),
                },
                on: n_sel == idx.len(),
                files: if n_sel == idx.len() {
                    idx.len().to_string()
                } else {
                    format!("{n_sel} / {}", idx.len())
                },
                size: util::human_size(idx.iter().map(|&i| files[i].size).sum()),
                date,
                kind_label: kinds.join(", "),
            });
            if open {
                rows.extend(idx.iter().map(|&i| {
                    let f = &files[i];
                    ScopeRow {
                        kind: RowKind::File {
                            index: i,
                            name: f.name.clone(),
                        },
                        on: selected[i],
                        files: String::new(),
                        size: util::human_size(f.size),
                        date: f.date().unwrap_or_else(|| "—".into()),
                        kind_label: f.kind.to_string(),
                    }
                }));
            }
        }

        let sort = self.scope.sort;
        let columns = [
            table::column(text(""), |r: ScopeRow| -> Element<'_, Message> {
                match r.kind {
                    RowKind::Folder { group, partly, .. } => {
                        let mut c =
                            checkbox(r.on).on_toggle(move |on| Message::ToggleFolder(group, on));
                        if partly {
                            // Some of the folder's files are ticked.
                            c = checkbox(true)
                                .on_toggle(move |_| Message::ToggleFolder(group, true))
                                .icon(checkbox::Icon {
                                    font: Font::DEFAULT,
                                    code_point: '−',
                                    size: None,
                                    line_height: text::LineHeight::default(),
                                    shaping: text::Shaping::Basic,
                                });
                        }
                        c.into()
                    }
                    RowKind::File { index, .. } => checkbox(r.on)
                        .on_toggle(move |on| Message::ToggleFile(index, on))
                        .into(),
                }
            })
            .width(28),
            table::column(
                sort_header("Folder / file", SortBy::Name, sort),
                |r: ScopeRow| -> Element<'_, Message> {
                    match r.kind {
                        RowKind::Folder { dir, open, .. } => {
                            let arrow = if open { "▾" } else { "▸" };
                            button(bold(format!("{arrow} {dir}")))
                                .style(style::ghost)
                                .padding(0)
                                .on_press(Message::ExpandFolder(dir))
                                .into()
                        }
                        RowKind::File { name, .. } => row![space().width(24), text(name)].into(),
                    }
                },
            )
            .width(Length::FillPortion(5)),
            table::column(bold("Files"), |r: ScopeRow| text(r.files)).width(80),
            table::column(bold("Size"), |r: ScopeRow| text(r.size)).width(90),
            table::column(sort_header("Date", SortBy::Date, sort), |r: ScopeRow| {
                text(r.date)
            })
            .width(Length::FillPortion(2)),
            table::column(bold("Kind"), |r: ScopeRow| text(r.kind_label))
                .width(Length::FillPortion(1)),
        ];
        page = page.push(
            scrollable(table(columns, rows).width(Length::Fill).padding_y(3)).height(Length::Fill),
        );
        page.into()
    }

    fn browse_button(&self, field: PathField) -> Element<'_, Message> {
        button("Browse…")
            .style(style::tonal)
            .on_press_maybe((!self.picking).then_some(Message::Browse(field)))
            .into()
    }

    fn inbox_tab(&self) -> Element<'_, Message> {
        let entries = &self.local;
        let inbox = &self.cfg.inbox;
        let inbox_set = !inbox.as_os_str().is_empty();

        let mut page = column![
            text("Send to the web version").size(20),
            text(format!(
                "What is in the download folder {}. Move the folders you are done with to the inbox, \
                 where the web version files them into the repository.",
                self.scope.dest
            )),
        ]
        .spacing(8);
        page = page.push(if inbox_set {
            text(format!("Inbox: {}", inbox.display()))
        } else {
            text("Set the inbox folder in Settings first.").color(ORANGE)
        });
        if !self.cfg.inbox_exclude.is_empty() {
            page = page.push(weak(format!(
                "Kept in the download folder: anything named {} (change in Settings).",
                self.cfg.inbox_exclude.join(", ")
            )));
        }

        let bytes: u64 = entries
            .iter()
            .filter(|e| self.local_sel.contains(&e.path))
            .map(|e| e.bytes)
            .sum();
        let can_move = inbox_set && !self.local_sel.is_empty();
        page = page.push(
            row![
                text(format!(
                    "{} of {} selected ({})",
                    self.local_sel.len(),
                    entries.len(),
                    util::human_size(bytes)
                )),
                button("All")
                    .style(style::tonal)
                    .on_press(Message::LocalAll),
                button("None")
                    .style(style::tonal)
                    .on_press(Message::LocalNone),
                button("Refresh")
                    .style(style::tonal)
                    .on_press(Message::LocalRefresh),
                tip(
                    button("Move selected to inbox")
                        .style(style::primary)
                        .on_press_maybe(can_move.then_some(Message::MoveToInbox)),
                    "Then opens the web version's Load page",
                ),
            ]
            .spacing(8)
            .align_y(Alignment::Center)
            .wrap(),
        );
        page = page.push(rule::horizontal(1));

        let rows: Vec<(LocalEntry, bool)> = entries
            .iter()
            .map(|e| (e.clone(), self.local_sel.contains(&e.path)))
            .collect();
        let columns = [
            table::column(
                text(""),
                |(e, on): (LocalEntry, bool)| -> Element<'_, Message> {
                    if e.excluded {
                        weak("excluded").into()
                    } else {
                        let p = e.path.clone();
                        checkbox(on)
                            .on_toggle(move |on| Message::LocalToggle(p.clone(), on))
                            .into()
                    }
                },
            )
            .width(70),
            table::column(
                bold("Folder"),
                |(e, _): (LocalEntry, bool)| -> Element<'_, Message> {
                    if e.excluded {
                        weak(e.name).into()
                    } else {
                        text(e.name).into()
                    }
                },
            )
            .width(Length::FillPortion(5)),
            table::column(bold("Files"), |(e, _): (LocalEntry, bool)| {
                text(e.files.to_string())
            })
            .width(80),
            table::column(bold("Size"), |(e, _): (LocalEntry, bool)| {
                text(util::human_size(e.bytes))
            })
            .width(Length::FillPortion(1)),
        ];
        page = page.push(
            scrollable(table(columns, rows).width(Length::Fill).padding_y(3)).height(Length::Fill),
        );
        page.into()
    }

    // ------------------------------------------------------------ Settings

    fn config_tab(&self) -> Element<'_, Message> {
        let c = &self.cfg_edit;
        let auto = self.auto_zoom;
        let label = |v: &str| match v.parse::<f32>() {
            Ok(z) => format!("{:.0}%", z * 100.0),
            Err(_) => format!("Auto ({:.0}%)", auto * 100.0),
        };
        let choices: Vec<ScaleChoice> = SCALES
            .iter()
            .map(|v| ScaleChoice {
                value: v,
                label: label(v),
            })
            .collect();
        let current = choices
            .iter()
            .find(|s| s.value == c.ui_scale)
            .cloned()
            .unwrap_or_else(|| ScaleChoice {
                value: "auto",
                label: label(&c.ui_scale),
            });

        let path_row = |field: PathField, name: &'static str, hint: &'static str, p: &PathBuf| {
            let on_input = move |s: String| Message::CfgPath(field, s);
            form_row_tip(
                name,
                hint,
                row![
                    input_field("", &p.to_string_lossy())
                        .on_input(on_input)
                        .width(Length::Fill),
                    self.browse_button(field),
                ]
                .spacing(6)
                .width(Length::Fill),
            )
        };

        column![
            path_row(
                PathField::CfgSource,
                "Download folder",
                "Where telescope downloads are saved on this computer",
                &c.source,
            ),
            path_row(
                PathField::CfgInbox,
                "Inbox folder",
                "The web version's incoming folder as this computer sees it, e.g. on the mounted NAS share",
                &c.inbox,
            ),
            form_row_tip(
                "Inbox excludes",
                "Folders with these names stay in the download folder when you send to the inbox; comma-separated",
                input_field("", &self.inbox_exclude_text)
                    .on_input(Message::ExcludeText)
                    .width(Length::Fill),
            ),
            form_row_tip(
                "Web version",
                "Address of the web version that keeps the catalogue",
                input_field("e.g. http://nas:8080", &c.web_url)
                    .on_input(Message::WebUrl)
                    .width(Length::Fill),
            ),
            form_row(
                "Interface size",
                row![
                    pick_list(choices, Some(current), Message::UiScale),
                    weak("Auto follows your screen resolution and desktop scaling. Ctrl +/- zooms, Ctrl 0 resets."),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            ),
            form_row(
                "Theme",
                theme_picker(&c.theme),
            ),
            form_row(
                "Seestar Wi-Fi",
                row![
                    input_field("", &c.seestar_host)
                        .on_input(Message::SeestarHost)
                        .width(Length::FillPortion(2)),
                    text("user"),
                    input_field("", &c.seestar_username)
                        .on_input(Message::SeestarUser)
                        .width(Length::FillPortion(1)),
                    text("password"),
                    input_field("", &c.seestar_password)
                        .on_input(Message::SeestarPass)
                        .secure(true)
                        .width(Length::FillPortion(1)),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            ),
            form_row(
                "DWARF Wi-Fi",
                input_field("", &c.dwarf_host)
                    .on_input(Message::DwarfHost)
                    .width(Length::Fill),
            ),
            form_row(
                "Stacked results",
                checkbox(c.include_stacked)
                    .label("Download the telescopes' own stacked results by default")
                    .on_toggle(Message::CfgIncludeStacked),
            ),
            space().height(8),
            text(format!("Config file: {}", self.cfg.path.display())),
            button("Save settings")
                .style(style::primary)
                .on_press(Message::SaveSettings),
        ]
        .spacing(10)
        .width(Length::Fill)
        // Room for the scrollbar.
        .padding(iced::Padding::ZERO.right(14))
        .into()
    }
}

/// A line of the telescope file list: a folder, or a file of an expanded folder.
#[derive(Clone)]
struct ScopeRow {
    kind: RowKind,
    on: bool,
    files: String,
    size: String,
    date: String,
    kind_label: String,
}

#[derive(Clone)]
enum RowKind {
    Folder {
        group: usize,
        dir: String,
        open: bool,
        partly: bool,
    },
    File {
        index: usize,
        name: String,
    },
}

/// The entries of the download folder, with their file counts and sizes.
fn list_folder(dir: &str, exclude: &[String]) -> Vec<LocalEntry> {
    let mut entries: Vec<LocalEntry> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            !p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .filter_map(|path| {
            let (mut files, mut bytes) = (0, 0);
            for f in walkdir::WalkDir::new(&path)
                .into_iter()
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().is_file())
            {
                files += 1;
                bytes += f.metadata().map(|m| m.len()).unwrap_or(0);
            }
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some(LocalEntry {
                excluded: exclude.iter().any(|x| x == &name),
                name,
                path,
                files,
                bytes,
            })
        })
        .collect();
    entries.sort_by_key(|e| e.name.to_lowercase());
    entries
}

fn pick_detected_usb<'a>(
    prev: &[Found],
    current: &'a [Found],
    current_usb_path: &str,
) -> Option<&'a Found> {
    let was_usb = |link: &Link| {
        prev.iter()
            .any(|p| matches!(&p.link, Link::Usb(_)) && &p.link == link)
    };
    if let Some(new_usb) = current
        .iter()
        .find(|f| matches!(&f.link, Link::Usb(_)) && !was_usb(&f.link))
    {
        return Some(new_usb);
    }
    if current.len() == 1 {
        return Some(&current[0]);
    }
    let cur_trimmed = current_usb_path.trim();
    if !cur_trimmed.is_empty() {
        let cur_path = Path::new(cur_trimmed);
        if let Some(existing) = current
            .iter()
            .find(|f| matches!(&f.link, Link::Usb(p) if p == cur_path))
        {
            return Some(existing);
        }
    }
    current.first()
}

// ---------------------------------------------------------------- Widgets

fn weak<'a>(s: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
    text(s).style(|theme: &Theme| text::Style {
        color: Some(
            theme
                .extended_palette()
                .background
                .strong
                .text
                .scale_alpha(0.6),
        ),
    })
}

fn bold<'a>(s: impl text::IntoFragment<'a>) -> iced::widget::Text<'a> {
    text(s).font(Font {
        weight: iced::font::Weight::Bold,
        ..Font::DEFAULT
    })
}

/// A button that shows whether its option is the chosen one.
fn toggle<'a>(label: impl text::IntoFragment<'a>, on: bool, msg: Message) -> Element<'a, Message> {
    button(text(label))
        .style(if on { style::primary } else { style::tonal })
        .on_press(msg)
        .into()
}

/// A text field in the app's rounded style.
fn input_field<'a>(placeholder: &str, value: &str) -> iced::widget::TextInput<'a, Message> {
    text_input(placeholder, value).style(style::input)
}

/// A gradient swatch per theme, with its name under it: our colourful
/// themes first, then Iced's own, each group wrapping onto more lines.
fn theme_picker<'a>(current: &str) -> Element<'a, Message> {
    let chosen = Look::find(current);
    let swatch = |look: &'static Look| -> Element<'a, Message> {
        let on = look == chosen;
        column![
            tip(
                button(space().width(28).height(28))
                    .padding(0)
                    .style(style::swatch(look, on))
                    .on_press(Message::SetTheme(look.id.as_str())),
                if look.dark {
                    "Dark theme"
                } else {
                    "Light theme"
                },
            ),
            if on {
                bold(look.label.as_str()).size(12)
            } else {
                weak(look.label.as_str()).size(12)
            },
        ]
        .spacing(4)
        .width(96)
        .align_x(Alignment::Center)
        .into()
    };
    let (ours, iced_own): (Vec<_>, Vec<_>) = style::looks()
        .iter()
        .partition(|l| !l.id.starts_with("iced-"));
    let group = |title: &'a str, looks: Vec<&'static Look>| {
        column![
            weak(title).size(12),
            iced::widget::Row::with_children(looks.into_iter().map(swatch))
                .spacing(4)
                .wrap()
                .vertical_spacing(10),
        ]
        .spacing(6)
    };
    column![group("Colourful", ours), group("Iced", iced_own)]
        .spacing(12)
        .max_width(900)
        .into()
}

/// A column title that sorts the telescope file list when clicked.
fn sort_header<'a>(title: &str, by: SortBy, sort: FileSort) -> Element<'a, Message> {
    button(bold(format!("{title}{}", sort.arrow(by))))
        .style(style::ghost)
        .padding(0)
        .on_press(Message::SortFiles(by))
        .into()
}

fn tip<'a>(content: impl Into<Element<'a, Message>>, hint: &'a str) -> Element<'a, Message> {
    tooltip(
        content,
        container(text(hint)).padding(6).style(style::card),
        tooltip::Position::Bottom,
    )
    .into()
}

fn form_row<'a>(label: &'a str, content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    row![text(label).width(140), content.into()]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
}

fn form_row_tip<'a>(
    label: &'a str,
    hint: &'a str,
    content: impl Into<Element<'a, Message>>,
) -> Element<'a, Message> {
    row![tip(text(label).width(140), hint), content.into()]
        .spacing(12)
        .align_y(Alignment::Center)
        .into()
}

fn job_status_row<'a>(name: &str, done: usize, total: usize, msg: String) -> Element<'a, Message> {
    let frac = if total > 0 {
        done as f32 / total as f32
    } else {
        0.0
    };
    let count = if total > 0 {
        format!("{done}/{total}")
    } else {
        String::new()
    };
    row![
        bold(name.to_string()),
        container(stack![
            progress_bar(0.0..=1.0, frac).length(260).girth(18),
            center(text(count).size(12)).width(260).height(18),
        ])
        .width(260),
        // The message is cut off rather than pushing Cancel off the right edge.
        container(text(msg).wrapping(text::Wrapping::None))
            .width(Length::Fill)
            .clip(true),
        button("Cancel")
            .style(style::tonal)
            .on_press(Message::CancelJob(name.to_string())),
    ]
    .spacing(10)
    .align_y(Alignment::Center)
    .into()
}

fn log_tab<'a>() -> Element<'a, Message> {
    let lines = logging::recent();
    let mut list = Column::new();
    for l in lines {
        let color = if l.contains("ERROR") {
            Some(LOG_RED)
        } else if l.contains("WARN") {
            Some(LOG_AMBER)
        } else {
            None
        };
        let mut t = text(l).font(Font::MONOSPACE).size(13);
        if let Some(c) = color {
            t = t.color(c);
        }
        list = list.push(t);
    }
    column![
        row![
            text(format!("{} lines", logging::count())),
            button("Clear")
                .style(style::tonal)
                .on_press(Message::ClearLog),
        ]
        .spacing(8)
        .align_y(Alignment::Center),
        rule::horizontal(1),
        scrollable(list)
            .anchor_bottom()
            .width(Length::Fill)
            .height(Length::Fill),
    ]
    .spacing(6)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_detected_usb_prefers_new_then_current_then_first() {
        let seestar = telescope::find("seestar").unwrap();
        let dwarf = telescope::find("dwarf").unwrap();
        let f_seestar = Found {
            telescope: seestar,
            link: Link::Usb(PathBuf::from("/Volumes/Seestar")),
            label: "Seestar on /Volumes/Seestar".into(),
        };
        let f_dwarf = Found {
            telescope: dwarf,
            link: Link::Usb(PathBuf::from("/Volumes/DWARF3")),
            label: "DWARF on /Volumes/DWARF3".into(),
        };

        let both = [f_seestar.clone(), f_dwarf.clone()];

        // Newly plugged-in drive wins over an already-present one.
        let picked =
            pick_detected_usb(std::slice::from_ref(&f_seestar), &both, "/Volumes/Seestar").unwrap();
        assert_eq!(picked.telescope.id(), "dwarf");

        // Single detected drive is chosen regardless of previous list.
        let picked = pick_detected_usb(
            std::slice::from_ref(&f_seestar),
            std::slice::from_ref(&f_seestar),
            "",
        )
        .unwrap();
        assert_eq!(picked.telescope.id(), "seestar");

        // When multiple are already present, keep the one matching current_usb_path.
        let picked = pick_detected_usb(&both, &both, "/Volumes/DWARF3").unwrap();
        assert_eq!(picked.telescope.id(), "dwarf");

        // Otherwise fall back to the first detected drive.
        let picked = pick_detected_usb(&both, &both, "/Volumes/Other").unwrap();
        assert_eq!(picked.telescope.id(), "seestar");

        assert!(pick_detected_usb(&[], &[], "").is_none());
    }

    #[test]
    fn group_files_keeps_folder_order() {
        let f = |dir: &str, name: &str| RemoteFile {
            path: format!("{dir}/{name}"),
            name: name.into(),
            size: 1,
            mtime: None,
            kind: "light",
            local_dir: dir.into(),
            folder: dir.into(),
        };
        let files = vec![f("b", "1"), f("a", "2"), f("b", "3")];
        let g = group_files(&files, FileSort::default());
        assert_eq!(g.len(), 2);
        assert_eq!(g[0], ("b".to_string(), vec![0, 2]));
        assert_eq!(g[1], ("a".to_string(), vec![1]));
    }

    #[test]
    fn group_files_sorts_by_name_and_date() {
        use std::time::UNIX_EPOCH;
        let f = |dir: &str, name: &str, secs: u64| RemoteFile {
            path: format!("{dir}/{name}"),
            name: name.into(),
            size: 1,
            mtime: Some(UNIX_EPOCH + Duration::from_secs(secs)),
            kind: "light",
            local_dir: dir.into(),
            folder: dir.into(),
        };
        let files = vec![f("b", "y", 30), f("A", "z", 10), f("b", "x", 20)];
        let by = |by, desc| FileSort { by: Some(by), desc };
        let g = group_files(&files, by(SortBy::Name, false));
        assert_eq!(g, vec![("A".into(), vec![1]), ("b".into(), vec![2, 0])]);
        let g = group_files(&files, by(SortBy::Name, true));
        assert_eq!(g, vec![("b".into(), vec![0, 2]), ("A".into(), vec![1])]);
        let g = group_files(&files, by(SortBy::Date, true));
        assert_eq!(g, vec![("b".into(), vec![0, 2]), ("A".into(), vec![1])]);
        let g = group_files(&files, by(SortBy::Date, false));
        assert_eq!(g, vec![("A".into(), vec![1]), ("b".into(), vec![2, 0])]);
        // Clicking the same column flips it; a new column starts fresh.
        let s = FileSort::default().click(SortBy::Name);
        assert_eq!(s, by(SortBy::Name, false));
        assert_eq!(s.click(SortBy::Name), by(SortBy::Name, true));
        assert_eq!(s.click(SortBy::Date), by(SortBy::Date, true));
    }
}
