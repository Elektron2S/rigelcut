use std::sync::mpsc::{Receiver, TryRecvError};

use eframe::egui;

use crate::i18n;
use crate::updater::{self, Download, REPOSITORY, Update, VERSION};

enum Operation<T> {
    Pending(Receiver<Result<T, String>>),
    Done(Result<T, String>),
}

impl<T> Operation<T> {
    fn poll(&mut self) {
        if let Self::Pending(rx) = self {
            match rx.try_recv() {
                Ok(result) => *self = Self::Done(result),
                Err(TryRecvError::Disconnected) => {
                    *self = Self::Done(Err(
                        i18n::t("update.task_stopped")
                    ));
                }
                Err(TryRecvError::Empty) => {}
            }
        }
    }
}

#[derive(Default)]
pub(super) struct AboutUi {
    open: bool,
    check: Option<Operation<Update>>,
    download: Option<Operation<Download>>,
}

impl AboutUi {
    pub(super) fn open(&mut self, ctx: &egui::Context) {
        self.open = true;
        if self.check.is_none() {
            self.check(ctx);
        }
    }

    fn check(&mut self, ctx: &egui::Context) {
        if self.busy() {
            return;
        }
        let ctx = ctx.clone();
        self.download = None;
        self.check = Some(Operation::Pending(updater::check_for_updates(move || {
            ctx.request_repaint()
        })));
    }

    fn busy(&self) -> bool {
        matches!(self.check, Some(Operation::Pending(_)))
            || matches!(
                self.download,
                Some(Operation::Pending(_) | Operation::Done(Ok(Download::Ready(_))))
            )
    }

    pub(super) fn poll(&mut self) {
        if let Some(check) = &mut self.check {
            check.poll();
        }
        if let Some(download) = &mut self.download {
            download.poll();
        }
    }

    pub(super) fn finish_download(&mut self, job_active: bool) {
        finish_download(&mut self.download, job_active, updater::launch_installer);
    }

    pub(super) fn show(
        &mut self,
        ctx: &egui::Context,
        below_menu: egui::Rect,
        job_active: bool,
        brand_icon: &egui::TextureHandle,
    ) {
        if !self.open {
            return;
        }
        let mut open = self.open;
        egui::Window::new(i18n::t("about.title"))
            .id(egui::Id::unique("about_rigelcut"))
            .resizable(false)
            .default_width(400.0)
            .constrain_to(below_menu)
            .vscroll(true)
            .open(&mut open)
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 12.0;
                    ui.image((brand_icon.id(), egui::Vec2::splat(48.0)));
                    ui.vertical(|ui| {
                        ui.horizontal(|ui| {
                            ui.heading("RigelCut");
                            ui.weak(format!("v{VERSION}"));
                        });
                        ui.label(i18n::t("app.description"));
                    });
                });
                ui.separator();
                egui::Grid::new("rigelcut_build_details")
                    .striped(true)
                    .show(ui, |ui| {
                        for (label, value) in [
                            (i18n::t("about.version"), VERSION),
                            (i18n::t("about.commit"), env!("RIGELCUT_GIT_SHA")),
                            (i18n::t("about.build_date"), env!("RIGELCUT_BUILD_DATE")),
                            (i18n::t("about.target"), env!("RIGELCUT_TARGET")),
                            (i18n::t("about.profile"), env!("RIGELCUT_PROFILE")),
                            (i18n::t("about.license"), env!("CARGO_PKG_LICENSE")),
                        ] {
                            ui.label(label);
                            ui.monospace(value);
                            ui.end_row();
                        }
                        ui.label(i18n::t("about.repository"));
                        ui.hyperlink_to("Elektron2S/rigelcut", REPOSITORY);
                        ui.end_row();
                    });
                ui.separator();
                self.updates(ui, job_active);
            });
        self.open = open;
    }

    fn updates(&mut self, ui: &mut egui::Ui, job_active: bool) {
        ui.heading(i18n::t("about.updates"));
        let busy = self.busy();
        if ui
            .add_enabled(!busy, egui::Button::new(i18n::t("about.check_updates")))
            .clicked()
        {
            self.check(ui.ctx());
        }
        match &self.check {
            None => {}
            Some(Operation::Pending(_)) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(i18n::t("about.checking"));
                });
            }
            Some(Operation::Done(Err(error))) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    i18n::tf("about.check_failed", &[("error", &i18n::core(error))]),
                );
            }
            Some(Operation::Done(Ok(Update::UpToDate))) => {
                ui.label(i18n::tf("about.up_to_date", &[("version", VERSION)]));
            }
            Some(Operation::Done(Ok(Update::Available(release)))) => {
                let latest = release
                    .tag_name
                    .strip_prefix('v')
                    .unwrap_or(&release.tag_name);
                ui.label(i18n::tf(
                    "about.update_available",
                    &[("current", VERSION), ("latest", latest)],
                ));
                if let Some(name) = release.name.as_deref().filter(|name| !name.is_empty()) {
                    ui.label(name);
                }
                if let Some(date) = release
                    .published_at
                    .as_deref()
                    .and_then(|date| date.split('T').next())
                    && !date.is_empty()
                {
                    ui.weak(i18n::tf("about.published", &[("date", date)]));
                }
                ui.horizontal(|ui| {
                    if release.installer().is_some()
                        && ui
                            .add_enabled(
                                !busy && !job_active,
                                egui::Button::new(i18n::t("about.download_update")),
                            )
                            .clicked()
                    {
                        let ctx = ui.ctx().clone();
                        self.download =
                            updater::download_update(release, move || ctx.request_repaint())
                                .map(Operation::Pending);
                    }
                    if ui.button(i18n::t("about.open_release")).clicked() {
                        ui.ctx().open_url(egui::OpenUrl::new_tab(&release.html_url));
                    }
                });
                if release.installer().is_none() {
                    ui.weak(i18n::t("about.no_installer"));
                } else if job_active {
                    ui.weak(i18n::t("about.finish_job_first"));
                }
                if let Some(notes) = release
                    .body
                    .as_deref()
                    .filter(|notes| !notes.trim().is_empty())
                {
                    ui.collapsing(i18n::t("update.release_notes"), |ui| {
                        ui.label(notes);
                    });
                }
            }
        }
        match &self.download {
            None => {}
            Some(Operation::Pending(_)) => {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(i18n::t("update.downloading"));
                });
            }
            Some(Operation::Done(Ok(Download::Ready(path)))) => {
                ui.label(i18n::t("update.wait_job"));
                ui.label(i18n::tf("update.downloaded_to", &[("path", &path.display().to_string())]));
            }
            Some(Operation::Done(Ok(Download::Launched(path)))) => {
                ui.label(i18n::t("update.started"));
                ui.label(i18n::tf("update.downloaded_to", &[("path", &path.display().to_string())]));
            }
            Some(Operation::Done(Ok(Download::Manual(path, reason)))) => {
                ui.label(i18n::core(reason));
                ui.label(i18n::tf("update.downloaded_to", &[("path", &path.display().to_string())]));
            }
            Some(Operation::Done(Err(error))) => {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    i18n::tf("update.download_failed", &[("error", &i18n::core(error))]),
                );
            }
        }
    }
}

fn finish_download(
    download: &mut Option<Operation<Download>>,
    job_active: bool,
    launch: impl FnOnce(&std::path::Path) -> Download,
) {
    if !job_active && let Some(Operation::Done(Ok(Download::Ready(path)))) = download {
        *download = Some(Operation::Done(Ok(launch(path))));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn queued_installer_cannot_be_discarded_by_an_update_check() {
        let mut about = AboutUi::default();
        assert!(!about.busy());
        let (_tx, rx) = mpsc::channel();
        about.download = Some(Operation::Pending(rx));
        assert!(about.busy());
        let path = std::path::PathBuf::from("installer");
        about.download = Some(Operation::Done(Ok(Download::Ready(path.clone()))));
        assert!(about.busy());
        about.check(&egui::Context::default());
        assert!(about.check.is_none());
        assert!(matches!(
            about.download,
            Some(Operation::Done(Ok(Download::Ready(file)))) if file == path
        ));
        about.download = Some(Operation::Done(Err("download failed".into())));
        assert!(!about.busy());
    }

    #[test]
    fn downloaded_installer_only_launches_when_idle() {
        let mut download = None;
        finish_download(&mut download, false, |_| panic!("nothing to launch"));
        download = Some(Operation::Done(Err("download failed".into())));
        finish_download(&mut download, false, |_| panic!("download failed"));

        let path = std::path::PathBuf::from("installer");
        download = Some(Operation::Done(Ok(Download::Ready(path.clone()))));
        finish_download(&mut download, true, |_| panic!("job is active"));
        assert!(matches!(
            download,
            Some(Operation::Done(Ok(Download::Ready(_))))
        ));
        finish_download(&mut download, false, |file| {
            assert_eq!(file, path);
            Download::Launched(file.into())
        });
        assert!(matches!(
            download,
            Some(Operation::Done(Ok(Download::Launched(_))))
        ));
        finish_download(&mut download, false, |_| panic!("already launched"));
    }

    #[test]
    fn polling_preserves_pending_work_and_records_its_result() {
        let (tx, rx) = mpsc::channel();
        let mut operation = Operation::Pending(rx);
        operation.poll();
        assert!(matches!(operation, Operation::Pending(_)));
        tx.send(Ok(Update::UpToDate)).unwrap();
        operation.poll();
        assert!(matches!(operation, Operation::Done(Ok(Update::UpToDate))));
    }

    #[test]
    fn polling_records_errors_and_detects_abandoned_tasks() {
        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let mut operation = Operation::Pending(rx);
        tx.send(Err("request failed".into())).unwrap();
        operation.poll();
        assert!(matches!(operation, Operation::Done(Err(ref error)) if error == "request failed"));

        let (tx, rx) = mpsc::channel::<Result<(), String>>();
        let mut operation = Operation::Pending(rx);
        drop(tx);
        operation.poll();
        assert!(matches!(operation, Operation::Done(Err(_))));
    }
}
