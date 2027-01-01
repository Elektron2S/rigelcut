use std::collections::HashMap;
use std::io::Cursor;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use eframe::egui;
use rigelcut::platform::{
    self, Client, Error, Metadata, Model, ModelFile, Page, Query, Sort, Storage,
};
use url::Url;

use super::{App, PendingUnsaved};
use crate::{dxf, i18n, import, model::Project};

#[derive(Clone, Debug, PartialEq, Eq)]
struct Ownership {
    server: String,
    user_id: u64,
    slug: String,
    filename: String,
}

struct ActiveModel {
    owner: Ownership,
    metadata: Metadata,
    import_notice: Option<String>,
}

#[derive(Debug)]
pub(super) struct DownloadedModel {
    file: tempfile::NamedTempFile,
    model: Model,
    source: ModelFile,
    owner: Option<Ownership>,
}

impl PartialEq for DownloadedModel {
    fn eq(&self, other: &Self) -> bool {
        self.file.path() == other.file.path()
    }
}

impl Eq for DownloadedModel {}

enum Event {
    Account(Storage),
    SignedOut,
    Listing(Page),
    Detail(Model),
    Download(Box<DownloadedModel>),
    Updated(Ownership, String, Metadata, u64),
    Published(Model, Metadata, u64),
}

type Operation = Receiver<(Client, Result<Event, Error>)>;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum View {
    #[default]
    Browse,
    Update,
    Publish,
}

struct Published {
    url: Option<Url>,
}

#[derive(Default)]
pub(super) struct PlatformUi {
    open: bool,
    view: View,
    client: Option<Client>,
    pending: Option<Operation>,
    error: Option<Error>,
    updated: bool,
    published: Option<Published>,
    publishing_current_document: bool,
    server: String,
    username: String,
    password: String,
    storage: Option<Storage>,
    query: Query,
    applied: Query,
    page: Option<Page>,
    detail: Option<Model>,
    thumbs: HashMap<u64, egui::TextureHandle>,
    previews: Option<Receiver<(u64, egui::ColorImage)>>,
    active: Option<ActiveModel>,
    draft: Metadata,
}

impl PlatformUi {
    pub(super) fn open_browser(&mut self, ctx: &egui::Context) {
        self.open = true;
        self.view = View::Browse;
        self.connect(ctx);
    }

    fn connect(&mut self, ctx: &egui::Context) {
        if self.client.is_none() && self.pending.is_none() {
            match Client::open() {
                Ok(client) => {
                    self.server = client.base().to_string();
                    self.client = Some(client);
                    if self.signed_in() {
                        self.refresh(ctx);
                    } else {
                        self.search(ctx, Query::default());
                    }
                }
                Err(error) => self.error = Some(error),
            }
        }
    }

    pub(super) fn reset_document(&mut self) {
        self.active = None;
        self.view = View::Browse;
        self.updated = false;
        self.published = None;
        self.publishing_current_document = false;
    }

    fn signed_in(&self) -> bool {
        self.client.as_ref().and_then(Client::user).is_some()
    }

    fn can_update(&self) -> bool {
        self.active.as_ref().is_some_and(|active| {
            self.client.as_ref().is_some_and(|client| {
                client.base().as_str() == active.owner.server
                    && client
                        .user()
                        .is_some_and(|user| user.id == active.owner.user_id)
            })
        })
    }

    fn start(
        &mut self,
        ctx: &egui::Context,
        run: impl FnOnce(&mut Client) -> Result<Event, Error> + Send + 'static,
    ) {
        let Some(mut client) = self.client.take() else {
            return;
        };
        self.error = None;
        let (tx, rx) = mpsc::channel();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        thread::spawn(move || {
            let event = run(&mut client);
            let _ = tx.send((client, event));
            ctx.request_repaint();
        });
    }

    fn refresh(&mut self, ctx: &egui::Context) {
        self.start(ctx, |client| {
            client.me().map(|account| Event::Account(account.storage))
        });
    }

    fn search(&mut self, ctx: &egui::Context, query: Query) {
        self.applied = query.clone();
        self.clear_listing();
        let server = self.server.clone();
        self.start(ctx, move |client| {
            client.set_base(&server)?;
            client.projects(&query).map(Event::Listing)
        });
    }

    fn clear_listing(&mut self) {
        self.detail = None;
        self.page = None;
        self.thumbs.clear();
        self.previews = None;
    }

    fn load_previews(&mut self, ctx: &egui::Context, page: &Page) {
        let Some(client) = &self.client else { return };
        let base = client.base().clone();
        let images: Vec<_> = page
            .items
            .iter()
            .filter_map(|model| Some((model.id, model.preview_url.clone()?)))
            .take(48)
            .collect();
        if images.is_empty() {
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.previews = Some(rx);
        let ctx = ctx.clone();
        thread::spawn(move || {
            for (id, url) in images {
                if let Ok(bytes) = platform::preview(base.clone(), &url)
                    && let Some(image) = decode_preview(bytes)
                {
                    if tx.send((id, image)).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            }
        });
    }

    fn account(&mut self, ui: &mut egui::Ui) {
        if let Some(user) = self.client.as_ref().and_then(Client::user) {
            let username = user.username.clone();
            ui.horizontal_wrapped(|ui| {
                ui.strong(i18n::tf("platform.signed_in", &[("username", &username)]));
                if let Some(storage) = self.storage {
                    ui.label(i18n::tf(
                        "platform.storage",
                        &[
                            (
                                "used",
                                &format!("{:.1}", storage.used_bytes as f64 / 1_048_576.0),
                            ),
                            (
                                "limit",
                                &format!("{:.1}", storage.limit_bytes as f64 / 1_048_576.0),
                            ),
                        ],
                    ));
                }
                if ui.small_button(i18n::t("platform.refresh")).clicked() {
                    self.refresh(ui.ctx());
                }
                if ui.small_button(i18n::t("platform.logout")).clicked() {
                    self.start(ui.ctx(), |client| {
                        client.logout().map(|()| Event::SignedOut)
                    });
                }
            });
        } else {
            ui.horizontal_wrapped(|ui| {
                ui.label(i18n::t("platform.server"));
                ui.text_edit_singleline(&mut self.server);
            });
            ui.horizontal_wrapped(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut self.username)
                        .hint_text(i18n::t("platform.username"))
                        .desired_width(125.0),
                );
                let password = ui.add(
                    egui::TextEdit::singleline(&mut self.password)
                        .password(true)
                        .hint_text(i18n::t("platform.password"))
                        .desired_width(125.0),
                );
                let valid = !self.username.trim().is_empty() && !self.password.is_empty();
                if ui
                    .add_enabled(valid, egui::Button::new(i18n::t("platform.login")))
                    .clicked()
                    || (valid
                        && password.lost_focus()
                        && ui.input(|input| input.key_pressed(egui::Key::Enter)))
                {
                    let username = self.username.trim().to_owned();
                    let password = std::mem::take(&mut self.password);
                    let server = self.server.clone();
                    self.clear_listing();
                    self.start(ui.ctx(), move |client| {
                        client.set_base(&server)?;
                        client.login(&username, &password)?;
                        client.me().map(|account| Event::Account(account.storage))
                    });
                }
            });
        }
    }

    fn browser(&mut self, ui: &mut egui::Ui) {
        let signed_in = self.signed_in();
        let previous_tab = (self.query.featured, self.query.mine);
        let previous_sort = self.query.sort;
        ui.horizontal_wrapped(|ui| {
            let mut tab = previous_tab;
            ui.selectable_value(&mut tab, (false, false), i18n::t("platform.all"));
            ui.selectable_value(&mut tab, (true, false), i18n::t("platform.featured"));
            ui.add_enabled_ui(signed_in, |ui| {
                ui.selectable_value(&mut tab, (false, true), i18n::t("platform.mine"));
            });
            (self.query.featured, self.query.mine) = tab;
            egui::ComboBox::from_id_salt("platform_sort")
                .selected_text(sort_label(self.query.sort))
                .show_ui(ui, |ui| {
                    for sort in [Sort::Popular, Sort::Newest, Sort::Likes] {
                        ui.selectable_value(&mut self.query.sort, sort, sort_label(sort));
                    }
                });
        });
        if previous_tab != (self.query.featured, self.query.mine)
            || previous_sort != self.query.sort
        {
            self.query.page = 1;
            self.search(ui.ctx(), self.query.clone());
            return;
        }
        ui.horizontal_wrapped(|ui| {
            let mut enter = false;
            for (value, hint) in [
                (&mut self.query.search, "platform.search"),
                (&mut self.query.category, "platform.category"),
                (&mut self.query.material, "platform.material"),
            ] {
                let response = ui.add(
                    egui::TextEdit::singleline(value)
                        .hint_text(i18n::t(hint))
                        .desired_width(135.0),
                );
                enter |=
                    response.lost_focus() && ui.input(|input| input.key_pressed(egui::Key::Enter));
            }
            if ui.button(i18n::t("platform.search")).clicked() || enter {
                self.query.page = 1;
                self.search(ui.ctx(), self.query.clone());
            }
        });

        if let Some(model) = &self.detail {
            ui.separator();
            ui.heading(&model.metadata.title);
            ui.label(i18n::tf("platform.by", &[("username", &model.username)]));
            model_engagement(ui, model);
            if let Some(description) = &model.metadata.description {
                ui.label(description);
            }
            for (key, value) in [
                ("platform.category", &model.metadata.category),
                ("platform.material", &model.metadata.material),
                ("platform.license", &model.metadata.license_type),
            ] {
                if let Some(value) = value {
                    ui.horizontal(|ui| {
                        ui.strong(i18n::t(key));
                        ui.label(value);
                    });
                }
            }
            let mut selected = None;
            for file in &model.files {
                ui.push_id(file.id, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(&file.filename);
                        if ui
                            .add_enabled(
                                file.extension().is_ok(),
                                egui::Button::new(i18n::t("platform.open_edit")),
                            )
                            .clicked()
                        {
                            selected = Some(file.clone());
                        }
                    });
                });
            }
            if !model.files.iter().any(|file| file.extension().is_ok()) {
                ui.label(i18n::t("platform.no_files"));
            }
            if let Some(source) = selected {
                let model = model.clone();
                self.start(ui.ctx(), move |client| {
                    let file = client.download(&source)?;
                    let owner = client
                        .user()
                        .filter(|_| model.is_owner)
                        .map(|user| Ownership {
                            server: client.base().to_string(),
                            user_id: user.id,
                            slug: model.slug.clone(),
                            filename: source.filename.clone(),
                        });
                    Ok(Event::Download(Box::new(DownloadedModel {
                        file,
                        model,
                        source,
                        owner,
                    })))
                });
            }
        }

        let Some(page) = &self.page else { return };
        ui.separator();
        if page.items.is_empty() {
            ui.label(i18n::t("platform.no_models"));
        }
        let mut slug = None;
        for model in &page.items {
            ui.push_id(model.id, |ui| {
                ui.group(|ui| {
                    ui.horizontal(|ui| {
                        if let Some(texture) = self.thumbs.get(&model.id) {
                            ui.add(egui::Image::new(texture).max_size(egui::vec2(72.0, 56.0)));
                        }
                        ui.vertical(|ui| {
                            if ui.link(&model.metadata.title).clicked() {
                                slug = Some(model.slug.clone());
                            }
                            ui.label(i18n::tf("platform.by", &[("username", &model.username)]));
                            model_engagement(ui, model);
                            ui.label(i18n::tf(
                                "platform.downloads",
                                &[("count", &model.download_count.to_string())],
                            ));
                        });
                    });
                });
            });
        }
        let current = page.page.unwrap_or(1);
        let total = page.total_pages.unwrap_or(current).max(current);
        let mut next_page = None;
        ui.horizontal(|ui| {
            if ui
                .add_enabled(current > 1, egui::Button::new(i18n::t("platform.previous")))
                .clicked()
            {
                next_page = Some(current - 1);
            }
            ui.label(i18n::tf(
                "platform.page",
                &[
                    ("current", &current.to_string()),
                    ("total", &total.to_string()),
                ],
            ));
            if ui
                .add_enabled(current < total, egui::Button::new(i18n::t("platform.next")))
                .clicked()
            {
                next_page = Some(current + 1);
            }
        });
        if let Some(slug) = slug {
            self.detail = None;
            self.start(ui.ctx(), move |client| {
                client.project(&slug).map(Event::Detail)
            });
        } else if let Some(page) = next_page {
            self.search(
                ui.ctx(),
                Query {
                    page,
                    ..self.applied.clone()
                },
            );
        }
    }
}

fn sort_label(sort: Sort) -> String {
    i18n::t(match sort {
        Sort::Popular => "platform.sort_popular",
        Sort::Newest => "platform.sort_newest",
        Sort::Likes => "platform.sort_likes",
    })
}

fn model_engagement(ui: &mut egui::Ui, model: &Model) {
    ui.horizontal_wrapped(|ui| {
        if model.featured {
            ui.strong(i18n::t("platform.featured"));
        }
        for (key, count) in [
            ("platform.likes", model.like_count),
            ("platform.makes", model.make_count),
        ] {
            ui.label(i18n::tf(key, &[("count", &count.to_string())]));
        }
    });
}

impl App {
    pub(super) fn platform_file_menu(&mut self, ui: &mut egui::Ui) {
        if ui.button(i18n::t("platform.title")).clicked() {
            self.platform.open_browser(ui.ctx());
            ui.close();
        }
        if ui
            .add_enabled(
                self.platform.pending.is_none(),
                egui::Button::new(i18n::t("platform.publish_menu")),
            )
            .clicked()
        {
            self.open_platform_publish(ui.ctx());
            ui.close();
        }
        if self.platform.can_update() && ui.button(i18n::t("platform.update_menu")).clicked() {
            self.platform.open = true;
            self.platform.view = View::Update;
            self.platform.updated = false;
            self.platform.error = None;
            if let Some(active) = &self.platform.active {
                self.platform.draft = active.metadata.clone();
            }
            ui.close();
        }
    }

    pub(super) fn platform_window(&mut self, ctx: &egui::Context, below_menu: egui::Rect) {
        let mut open = self.platform.open;
        if !open {
            return;
        }
        egui::Window::new(i18n::t("platform.title"))
            .id(egui::Id::unique("online_platform"))
            .open(&mut open)
            .default_width(530.0)
            .default_height(420.0)
            .constrain_to(below_menu)
            .vscroll(true)
            .show(ctx, |ui| {
                if let Some(error) = self.platform.error {
                    ui.colored_label(ui.visuals().error_fg_color, error_message(error));
                }
                if let Some(published) = &self.platform.published {
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(i18n::t("platform.published"));
                        if let Some(url) = &published.url {
                            ui.hyperlink_to(i18n::t("platform.view_published"), url.as_str());
                        }
                    });
                }
                if self.platform.pending.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(i18n::t("platform.loading"));
                    });
                    return;
                }
                if self.platform.client.is_none() {
                    if ui.button(i18n::t("platform.refresh")).clicked() {
                        self.platform.connect(ctx);
                    }
                    return;
                }
                self.platform.account(ui);
                if self.platform.pending.is_some() {
                    return;
                }
                ui.separator();
                let signed_in = self.platform.signed_in();
                if self.platform.view != View::Publish
                    && signed_in
                    && ui.button(i18n::t("platform.publish")).clicked()
                {
                    self.open_platform_publish(ctx);
                }
                if self.platform.view != View::Browse
                    && ui.button(i18n::t("platform.all")).clicked()
                {
                    self.platform.view = View::Browse;
                }
                match self.platform.view {
                    View::Update if self.platform.can_update() => self.platform_update_form(ui),
                    View::Publish if signed_in => self.platform_publish_form(ui),
                    View::Publish => {
                        ui.label(i18n::t("platform.error_auth"));
                    }
                    _ => self.platform.browser(ui),
                }
            });
        self.platform.open = open;
        if !open {
            self.platform.password.clear();
        }
    }

    fn platform_update_form(&mut self, ui: &mut egui::Ui) {
        ui.heading(i18n::t("platform.update_menu"));
        ui.label(i18n::t("platform.update_help"));
        if let Some(notice) = self
            .platform
            .active
            .as_ref()
            .and_then(|active| active.import_notice.as_deref())
        {
            ui.colored_label(ui.visuals().warn_fg_color, i18n::core(notice));
        }
        if self.platform.updated {
            ui.label(i18n::t("platform.updated"));
        }
        if metadata_form(ui, &mut self.platform.draft, "platform.update")
            && let Some(active) = &self.platform.active
        {
            let owner = active.owner.clone();
            let metadata = self.platform.draft.clone();
            let project = self.project.clone();
            let revision = self.doc_rev;
            self.platform.updated = false;
            self.platform.start(ui.ctx(), move |client| {
                let model = client.project(&owner.slug)?;
                let source = model
                    .files
                    .iter()
                    .find(|file| file.filename == owner.filename)
                    .ok_or(Error::InvalidResponse)?;
                let filename = client.update(&model, source.id, &metadata, &project)?;
                Ok(Event::Updated(owner, filename, metadata, revision))
            });
        }
    }

    fn open_platform_publish(&mut self, ctx: &egui::Context) {
        if self.platform.view != View::Publish {
            self.platform.draft = Metadata::default();
        }
        if self.platform.draft.title.trim().is_empty()
            && let Some(stem) = self
                .project_path
                .as_deref()
                .and_then(std::path::Path::file_stem)
        {
            self.platform.draft.title = stem.to_string_lossy().into_owned();
        }
        self.platform.view = View::Publish;
        self.platform.open = true;
        self.platform.error = None;
        self.platform.published = None;
        self.platform.connect(ctx);
    }

    fn platform_publish_form(&mut self, ui: &mut egui::Ui) {
        ui.heading(i18n::t("platform.publish_menu"));
        if metadata_form(ui, &mut self.platform.draft, "platform.publish") {
            let metadata = self.platform.draft.clone();
            let project = self.project.clone();
            let revision = self.doc_rev;
            self.platform.publishing_current_document = true;
            self.platform.start(ui.ctx(), move |client| {
                let model = client.publish(&metadata, &project)?;
                Ok(Event::Published(model, metadata, revision))
            });
        }
    }

    pub(super) fn poll_platform(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.platform.previews {
            for (id, image) in rx.try_iter() {
                self.platform.thumbs.insert(
                    id,
                    ctx.load_texture(
                        format!("platform:{id}"),
                        image,
                        egui::TextureOptions::LINEAR,
                    ),
                );
            }
        }
        if self.pending_unsaved.is_some() {
            return;
        }
        let Some(rx) = &self.platform.pending else {
            return;
        };
        let event = match rx.try_recv() {
            Ok((client, event)) => {
                self.platform.client = Some(client);
                event
            }
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err(Error::Network),
        };
        self.platform.pending = None;
        let publishing_current_document =
            std::mem::take(&mut self.platform.publishing_current_document);
        if !self.platform.signed_in() {
            self.platform.storage = None;
            if self.platform.query.mine || self.platform.applied.mine {
                self.platform.query.mine = false;
                self.platform.applied.mine = false;
                self.platform.clear_listing();
            }
        }
        match event {
            Ok(Event::Account(storage)) => {
                self.platform.storage = Some(storage);
                self.platform.search(ctx, self.platform.applied.clone());
            }
            Ok(Event::SignedOut) => {
                self.platform.view = View::Browse;
                self.platform.search(ctx, self.platform.applied.clone());
            }
            Ok(Event::Listing(page)) => {
                self.platform.load_previews(ctx, &page);
                self.platform.page = Some(page);
            }
            Ok(Event::Detail(model)) => self.platform.detail = Some(model),
            Ok(Event::Download(download)) => {
                self.request_transition(ctx, PendingUnsaved::OpenOnline(download));
            }
            Ok(Event::Updated(owner, filename, metadata, revision)) => {
                if let Some(active) = &mut self.platform.active
                    && active.owner == owner
                {
                    active.owner.filename = filename;
                    active.metadata = metadata;
                    self.platform.updated = true;
                    if self.project_path.is_none() && self.doc_rev == revision {
                        self.mark_clean();
                    }
                }
                self.info(i18n::t("platform.updated"));
            }
            Ok(Event::Published(model, metadata, revision)) => {
                self.finish_platform_publish(
                    model,
                    metadata,
                    revision,
                    publishing_current_document,
                );
            }
            Err(error) => self.platform.error = Some(error),
        }
    }

    fn finish_platform_publish(
        &mut self,
        model: Model,
        metadata: Metadata,
        revision: u64,
        current_document: bool,
    ) {
        let client = self.platform.client.as_ref();
        let url = model.detail_url.as_deref().and_then(|raw| {
            let url = client?.base().join(raw).ok()?;
            (matches!(url.scheme(), "http" | "https")
                && url.has_host()
                && url.username().is_empty()
                && url.password().is_none())
            .then_some(url)
        });
        self.platform.published = Some(Published { url });
        self.platform.view = View::Browse;
        if current_document {
            self.platform.active = client.and_then(|client| {
                Some(ActiveModel {
                    owner: published_owner(&model, client.base(), client.user()?.id)?,
                    metadata,
                    import_notice: None,
                })
            });
            if self.project_path.is_none()
                && self.project.linked_file.is_none()
                && self.doc_rev == revision
            {
                self.mark_clean();
            }
        }
        self.info(i18n::t("platform.published"));
    }

    pub(super) fn install_online_model(&mut self, download: DownloadedModel) {
        let path = download.file.path();
        let result = match download.source.extension() {
            Ok("rcut") => Project::load(path).map(|project| (project, None)),
            Ok(ext) => {
                let mut project = Project::default();
                let tolerance = self.settings.curve_tolerance;
                let result = if ext == "svg" {
                    import::import_downloaded_svg(&mut project, path, tolerance)
                        .map(|(_, report)| report.notice())
                } else {
                    dxf::import_dxf(&mut project, path, tolerance).map(|(_, report)| {
                        let summary = report.summary();
                        (!summary.is_empty()).then_some(summary)
                    })
                };
                result.map(|notice| (project, notice))
            }
            Err(_) => {
                self.platform.error = Some(Error::UnsupportedFile);
                return;
            }
        };
        match result {
            Ok((project, import_notice)) => {
                self.install_project(project, None);
                self.mark_clean();
                let mut message = i18n::tf(
                    "platform.opened",
                    &[("title", &download.model.metadata.title)],
                );
                if let Some(notice) = &import_notice {
                    message.push(' ');
                    message.push_str(&i18n::core(notice));
                }
                self.platform.active = download.owner.map(|owner| ActiveModel {
                    owner,
                    metadata: download.model.metadata,
                    import_notice,
                });
                self.platform.open = false;
                self.info(message);
            }
            Err(error) => self.error(i18n::tf(
                "msg.open_failed",
                &[("error", &format!("{error:#}"))],
            )),
        }
    }
}

fn published_owner(model: &Model, server: &Url, user_id: u64) -> Option<Ownership> {
    let file = model
        .files
        .iter()
        .find(|file| file.extension() == Ok("rcut"))
        .or_else(|| model.files.first())?;
    Some(Ownership {
        server: server.to_string(),
        user_id,
        slug: model.slug.clone(),
        filename: file.filename.clone(),
    })
}

fn metadata_form(ui: &mut egui::Ui, draft: &mut Metadata, submit: &str) -> bool {
    ui.label(i18n::t("platform.model_title"));
    ui.text_edit_singleline(&mut draft.title);
    ui.label(i18n::t("platform.description"));
    ui.text_edit_multiline(draft.description.get_or_insert_with(String::new));
    for (label, value) in [
        ("platform.category", &mut draft.category),
        ("platform.material", &mut draft.material),
        ("platform.license", &mut draft.license_type),
    ] {
        ui.label(i18n::t(label));
        ui.text_edit_singleline(value.get_or_insert_with(String::new));
    }
    ui.add_enabled(
        !draft.title.trim().is_empty(),
        egui::Button::new(i18n::t(submit)),
    )
    .clicked()
}

fn decode_preview(bytes: Vec<u8>) -> Option<egui::ColorImage> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let thumbnail = reader.decode().ok()?.thumbnail(144, 112).into_rgba8();
    Some(egui::ColorImage::from_rgba_unmultiplied(
        [thumbnail.width() as usize, thumbnail.height() as usize],
        thumbnail.as_raw(),
    ))
}

fn error_message(error: Error) -> String {
    i18n::t(match error {
        Error::Address => "platform.error_address",
        Error::Network => "platform.error_network",
        Error::InvalidResponse => "platform.error_response",
        Error::Http(401) => "platform.error_auth",
        Error::Http(403) => "platform.error_forbidden",
        Error::Http(413) | Error::TooLarge => "platform.error_large",
        Error::SessionFile => "platform.error_session",
        Error::File => "platform.error_file",
        Error::UnsupportedFile => "platform.no_files",
        Error::Http(status) => {
            return i18n::tf("platform.error_http", &[("status", &status.to_string())]);
        }
    })
}

#[cfg(test)]
pub(in crate::app) mod tests {
    use std::io::Write;

    use super::*;
    use crate::app::tests::headless_app;

    fn download(extension: &str, contents: &[u8]) -> DownloadedModel {
        let mut file = tempfile::Builder::new()
            .suffix(&format!(".{extension}"))
            .tempfile()
            .unwrap();
        file.write_all(contents).unwrap();
        DownloadedModel {
            file,
            model: serde_json::from_str(
                r#"{"id":1,"slug":"box","title":"Box","username":"owner","is_owner":true}"#,
            )
            .unwrap(),
            source: ModelFile {
                id: 1,
                filename: format!("box.{extension}"),
                download_url: "/box".into(),
            },
            owner: Some(Ownership {
                server: platform::DEFAULT_URL.into(),
                user_id: 1,
                slug: "box".into(),
                filename: format!("box.{extension}"),
            }),
        }
    }

    pub(in crate::app) fn attach_owned_platform_model(app: &mut App) {
        app.install_online_model(download(
            "rcut",
            &serde_json::to_vec(&Project::default()).unwrap(),
        ));
        assert!(has_platform_model(app));
    }

    pub(in crate::app) fn has_platform_model(app: &App) -> bool {
        app.platform.active.is_some()
    }

    #[test]
    fn published_model_prefers_the_first_rcut_file_for_updates() {
        let mut model: Model = serde_json::from_str(
            r#"{"id":1,"slug":"box","title":"Box","username":"owner","files":[
                {"id":2,"filename":"thumb.svg","download_url":"/thumb.svg"},
                {"id":3,"filename":"box.RCUT","download_url":"/box.rcut"},
                {"id":4,"filename":"other.rcut","download_url":"/other.rcut"}
            ]}"#,
        )
        .unwrap();
        let server = Url::parse(platform::DEFAULT_URL).unwrap();
        assert_eq!(
            published_owner(&model, &server, 7).unwrap(),
            Ownership {
                server: server.to_string(),
                user_id: 7,
                slug: "box".into(),
                filename: "box.RCUT".into(),
            }
        );
        model.files.truncate(1);
        assert_eq!(
            published_owner(&model, &server, 7).unwrap().filename,
            "thumb.svg"
        );
        model.files.clear();
        assert!(published_owner(&model, &server, 7).is_none());
    }

    #[test]
    fn publish_only_cleans_the_current_unchanged_document_without_a_local_file() {
        let model: Model =
            serde_json::from_str(r#"{"id":1,"slug":"box","title":"Box","username":"owner"}"#)
                .unwrap();
        let mut app = headless_app();
        app.changed();
        let revision = app.doc_rev;
        app.finish_platform_publish(model.clone(), model.metadata.clone(), revision, true);
        assert!(!app.is_dirty());
        assert!(app.platform.published.as_ref().unwrap().url.is_none());

        app.changed();
        app.finish_platform_publish(model.clone(), model.metadata.clone(), revision, true);
        assert!(app.is_dirty());

        let revision = app.doc_rev;
        app.finish_platform_publish(model.clone(), model.metadata.clone(), revision, false);
        assert!(app.is_dirty());

        app.project_path = Some("box.rcut".into());
        app.finish_platform_publish(model.clone(), model.metadata.clone(), revision, true);
        assert!(app.is_dirty());

        app.project_path = None;
        app.project.linked_file = Some("linked.svg".into());
        app.finish_platform_publish(model.clone(), model.metadata.clone(), revision, true);
        assert!(app.is_dirty());
    }

    #[test]
    fn opening_a_model_checks_unsaved_changes_and_clears_ownership_on_new_documents() {
        let mut app = headless_app();
        let ctx = app.egui_ctx.clone();
        app.changed();
        let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="5" height="5"/></svg>"#;
        app.request_transition(
            &ctx,
            PendingUnsaved::OpenOnline(Box::new(download("svg", svg))),
        );
        assert!(app.is_dirty() && app.project.objects.is_empty());
        app.resolve_unsaved_cancel();
        assert!(app.platform.active.is_none());
        app.request_transition(
            &ctx,
            PendingUnsaved::OpenOnline(Box::new(download("svg", svg))),
        );
        app.resolve_unsaved_discard(&ctx);
        assert_eq!(app.project.objects.len(), 1);
        assert!(app.project.linked_file.is_none());
        assert_eq!(app.platform.active.as_ref().unwrap().owner.slug, "box");
        app.request_transition(&ctx, PendingUnsaved::New);
        assert!(app.platform.active.is_none());
    }

    #[test]
    fn invalid_download_leaves_current_document_and_ownership_untouched() {
        let mut app = headless_app();
        app.install_online_model(download(
            "rcut",
            &serde_json::to_vec(&Project::default()).unwrap(),
        ));
        let rev = app.doc_rev;
        app.install_online_model(download("rcut", b"invalid"));
        assert_eq!(app.doc_rev, rev);
        assert_eq!(
            app.platform.active.as_ref().unwrap().owner.filename,
            "box.rcut"
        );
        assert!(app.last_error.is_some());
    }

    #[test]
    fn skipped_online_artwork_warns_on_open_and_remains_visible_for_update() {
        let svg = br##"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
            <defs><mask id="hide"><rect width="10" height="10" fill="black"/></mask></defs>
            <rect width="5" height="5" mask="url(#hide)"/><rect width="3" height="3"/>
            </svg>"##;
        let dxf = b"0\nSECTION\n2\nENTITIES\n0\nHATCH\n8\n0\n0\nLINE\n8\n0\n10\n0\n20\n0\n11\n3\n21\n4\n0\nENDSEC\n0\nEOF\n";
        for (extension, contents, expected) in [
            (
                "svg",
                svg.as_slice(),
                "SVG masks are unsupported; masked artwork was skipped",
            ),
            ("dxf", dxf.as_slice(), "skipped 1 HATCH"),
        ] {
            let mut app = headless_app();
            app.install_online_model(download(extension, contents));
            let active = app.platform.active.as_ref().unwrap();
            let notice = active.import_notice.as_deref().unwrap();
            assert!(notice.contains(expected), "{notice}");
            assert!(
                app.message
                    .as_ref()
                    .unwrap()
                    .0
                    .contains(&i18n::core(notice))
            );
            assert_eq!(app.project.objects.len(), 1);
        }
    }
}
