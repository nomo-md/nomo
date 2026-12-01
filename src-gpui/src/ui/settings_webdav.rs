use super::*;
use crate::webdav::{self as dav, Config, Provider};
use gpui::{AsyncApp, EventEmitter};
use std::io;

const JIANGUOYUN_URL: &str = "https://dav.jianguoyun.com/dav/";

struct Removed;
impl EventEmitter<Removed> for CloudCard {}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CardAction {
    Test,
    Save,
    Discard,
    MarkRemoval,
    ConfirmRemoval,
}

impl CardAction {
    fn label(self) -> &'static str {
        match self {
            Self::Test => "dav.test",
            Self::Save => "dav.save",
            Self::Discard => "dav.discard",
            Self::MarkRemoval => "dav.remove",
            Self::ConfirmRemoval => "dav.confirmRemove",
        }
    }
}

pub(super) struct CloudCard {
    saved: Option<Config>,
    provider: Provider,
    pending_removal: bool,
    pub(super) provider_open: bool,
    name: Entity<TextField>,
    address: Entity<TextField>,
    root: Entity<TextField>,
    user: Entity<TextField>,
    password: Entity<TextField>,
    name_error: bool,
    busy: bool,
    status: Option<UiMessage>,
    _subscriptions: Vec<Subscription>,
}

impl SettingsWindow {
    fn append_cloud(&mut self, config: Option<Config>, window: &mut Window, cx: &mut Context<Self>) -> Entity<CloudCard> {
        let card = cx.new(|cx| {
            let mut card = CloudCard::new(config, cx);
            let address_focus = card.address.read(cx).focus_handle(cx);
            card._subscriptions.push(cx.on_blur(&address_focus, window, |card, _, cx| {
                card.finish_address_edit(cx);
            }));
            card
        });
        let subscription = cx.subscribe(&card, |this, removed, _: &Removed, cx| {
            if let Some(cards) = &mut this.cloud_cards {
                cards.retain(|(card, _)| card != &removed);
            }
            cx.notify();
        });
        self.cloud_cards.get_or_insert_with(Vec::new).push((card.clone(), subscription));
        card
    }

    fn choose_offline_location(&mut self, cx: &mut Context<Self>) {
        if self.cloud_migrating {
            return;
        }
        self.cloud_migrating = true;
        self.cloud_location_error = None;
        let response = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(
                ToolbarLocale::current(cx)
                    .app_text("dav.changeLocation")
                    .into(),
            ),
        });
        cx.spawn(async move |this, cx| {
            let result = async {
                let selected = response
                    .await
                    .map_err(io::Error::other)?
                    .map_err(io::Error::other)?;
                if let Some(path) = selected.and_then(|paths| paths.into_iter().next()) {
                    cx.background_executor()
                        .spawn(async move { dav::offline::migrate(&path) })
                        .await?;
                }
                Ok::<_, io::Error>(())
            }
            .await;
            let _ = this.update(cx, |view, cx| {
                view.cloud_location_error = result.err().map(|e| e.to_string());
                view.cloud_location = dav::offline::base().ok();
                view.cloud_migrating = false;
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    pub(super) fn render_webdav(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        if self.cloud_cards.is_none() {
            let saved = dav::workspaces();
            if saved.is_empty() {
                self.append_cloud(None, window, cx);
            } else {
                for (_, config) in saved {
                    self.append_cloud(Some(config), window, cx);
                }
            }
        }
        let locale = ToolbarLocale::current(cx);
        if self.cloud_location.is_none() {
            match dav::offline::base() {
                Ok(path) => self.cloud_location = Some(path),
                Err(e) => self.cloud_location_error = Some(e.to_string()),
            }
        }
        let location = self.cloud_location.clone();
        let display = location
            .as_ref()
            .map(|p| p.to_string_lossy().trim_start_matches(r"\\?\").to_owned())
            .unwrap_or_default();
        let panel = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .p(px(14.))
            .border_1()
            .border_color(theme.border)
            .rounded(px(10.))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(locale.app_text("dav.offlineFolder")),
            )
            .child(div().text_sm().text_color(theme.muted).child(display))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        button(
                            "cloud-open-folder",
                            locale.app_text("dav.openLocation"),
                            Some(IconName::FolderOpen),
                            ButtonKind::Secondary,
                            theme,
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            if let Some(p) = &location {
                                match std::fs::create_dir_all(p).and_then(|_| {
                                    url::Url::from_directory_path(p)
                                        .map_err(|_| io::Error::other("无法打开目录"))
                                }) {
                                    Ok(url) => cx.open_url(url.as_str()),
                                    Err(e) => {
                                        view.cloud_location_error = Some(e.to_string());
                                        cx.notify();
                                    }
                                }
                            }
                        })),
                    )
                    .child(
                        button(
                            "cloud-change-folder",
                            locale.app_text(if self.cloud_migrating {
                                "dav.migrating"
                            } else {
                                "dav.changeLocation"
                            }),
                            None,
                            if self.cloud_migrating {
                                ButtonKind::Disabled
                            } else {
                                ButtonKind::Secondary
                            },
                            theme,
                        )
                        .on_click(cx.listener(|view, _, _, cx| view.choose_offline_location(cx))),
                    ),
            )
            .when_some(self.cloud_location_error.clone(), |el, message| {
                el.child(div().text_sm().text_color(theme.warning).child(message))
            });
        let cards = self
            .cloud_cards
            .iter()
            .flatten()
            .map(|(card, _)| card.clone());
        let add = button(
            "cloud-add",
            locale.app_text("dav.addCloud"),
            Some(IconName::Plus),
            ButtonKind::Secondary,
            theme,
        )
        .w_full()
        .h(px(38.))
        .justify_center()
        .on_click(cx.listener(|this, _, window, cx| {
            let card = this.append_cloud(None, window, cx);
            window.focus(&card.read(cx).name.read(cx).focus_handle(cx), cx);
            this.scroll.scroll_to_bottom();
            cx.notify();
        }));
        vec![
            div()
                .w_full()
                .flex()
                .flex_col()
                .gap(px(14.))
                .child(panel)
                .children(cards)
                .child(add)
                .into_any_element(),
        ]
    }

}

impl Provider {
    const ALL: [Self; 4] = [Self::Custom, Self::Jianguoyun, Self::Nextcloud, Self::Synology];

    fn label(self, locale: ToolbarLocale) -> &'static str {
        match self {
            Self::Custom => locale.app_text("dav.custom"),
            Self::Jianguoyun => locale.app_text("dav.jianguoyun"),
            Self::Nextcloud => "Nextcloud",
            Self::Synology => locale.app_text("dav.synology"),
        }
    }

    fn preset(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::Custom => None,
            Self::Jianguoyun => Some((JIANGUOYUN_URL, "dav.jianguoyunHint")),
            Self::Nextcloud => Some(("https://your-server/remote.php/dav/files/USERNAME/", "dav.nextcloudHint")),
            Self::Synology => Some(("http://your-nas-ip:5005/", "dav.synologyHint")),
        }
    }

}

impl CloudCard {
    fn new(saved: Option<Config>, cx: &mut Context<Self>) -> Self {
        let initial = saved.clone().unwrap_or_default();
        let mut field = |value: &str, password: bool| cx.new(|cx| {
            let mut field = TextField::new("", cx);
            field.set_settings_style();
            field.password = password;
            field.content = value.into();
            field
        });
        let mut card = Self {
            provider: initial.provider, provider_open: false, busy: false, status: None, name_error: false,
            pending_removal: false,
            name: field(&initial.name, false), address: field(&initial.address, false),
            root: field(if initial.root.is_empty() { "/" } else { &initial.root }, false),
            user: field(&initial.username, false), password: field("", true), saved, _subscriptions: Vec::new(),
        };
        card.address.update(cx, |field, cx| field.set_placeholder(JIANGUOYUN_URL, cx));
        for field in [&card.name, &card.address, &card.root, &card.user, &card.password] {
            let subscription = cx.subscribe(field, |card, field, event, cx| {
                if !matches!(event, FieldEvent::Changed) { return; }
                if field == card.name && card.name_error && !field.read(cx).content.trim().is_empty() {
                    card.name_error = false;
                    field.update(cx, |field, cx| field.set_invalid(false, cx));
                }
                if !card.busy && card.has_edits(cx) {
                    card.status = None;
                }
                cx.notify();
            });
            card._subscriptions.push(subscription);
        }
        card
    }

    pub(super) fn composing(&self, window: &Window, cx: &App) -> bool {
        [&self.name, &self.address, &self.root, &self.user, &self.password].iter().any(|field| {
            let field = field.read(cx);
            field.is_composing() && field.focus_handle(cx).is_focused(window)
        })
    }

    fn config(&self, cx: &App) -> Config {
        let text = |field: &Entity<TextField>| field.read(cx).content.trim().to_owned();
        Config { name: text(&self.name), provider: self.provider, address: text(&self.address),
            root: text(&self.root), username: text(&self.user) }
    }

    fn has_edits(&self, cx: &App) -> bool {
        let Some(saved) = &self.saved else { return true; };
        self.pending_removal || self.provider != saved.provider
            || self.name.read(cx).content != saved.name
            || self.address.read(cx).content != saved.address
            || self.root.read(cx).content != if saved.root.is_empty() { "/" } else { &saved.root }
            || self.user.read(cx).content != saved.username
            || !self.password.read(cx).content.is_empty()
    }

    fn change_provider(&mut self, provider: Provider, cx: &mut Context<Self>) {
        self.provider_open = false;
        if self.provider != provider && !self.busy && !self.pending_removal {
            self.provider = provider;
            if let Some((address, _)) = provider.preset() {
                self.address.update(cx, |field, cx| field.set_text(address, cx));
            }
            self.status = None;
        }
        cx.notify();
    }

    fn finish_address_edit(&mut self, cx: &mut Context<Self>) {
        if self.provider == Provider::Custom || self.busy || self.pending_removal { return; }
        let address = &self.address.read(cx).content;
        if self.saved.as_ref().is_some_and(|saved| saved.provider == self.provider && saved.address == *address) {
            return;
        }
        if self.provider != Provider::from_address(address) {
            self.provider = Provider::Custom;
            cx.notify();
        }
    }

    fn restore_saved_fields(&mut self, saved: &Config, cx: &mut Context<Self>) {
        self.pending_removal = false;
        self.provider_open = false;
        self.provider = saved.provider;
        self.name_error = false;
        self.status = None;
        for (entity, text) in [
            (&self.name, saved.name.as_str()),
            (&self.address, saved.address.as_str()),
            (&self.root, if saved.root.is_empty() { "/" } else { saved.root.as_str() }),
            (&self.user, saved.username.as_str()),
            (&self.password, ""),
        ] {
            if entity.read(cx).content != text {
                entity.update(cx, |field, cx| field.set_text(text, cx));
            }
        }
        self.name.update(cx, |field, cx| field.set_invalid(false, cx));
        cx.notify();
    }

    fn provider_control(&self, width: f32, viewport: gpui::Size<gpui::Pixels>, locale: ToolbarLocale,
        theme: &Theme, cx: &Context<Self>) -> impl IntoElement {
        let options = if self.provider_open {
            Provider::ALL.into_iter().enumerate().map(|(index, provider)| {
                select_option(("cloud-provider-option", index), provider.label(locale), provider == self.provider, theme)
                    .on_click(cx.listener(move |card, _, _, cx| {
                        cx.stop_propagation();
                        card.change_provider(provider, cx);
                    })).into_any_element()
            }).collect()
        } else { Vec::new() };
        let weak = cx.entity().downgrade();
        let trigger = select("cloud-provider", self.provider.label(locale), self.provider_open, width, viewport,
            crate::ui::popup::reduced_motion(cx), theme, options, move |_, cx| {
                let _ = weak.update(cx, |card, cx| { card.provider_open = false; cx.notify(); });
            });
        div().id("cloud-provider-wrap").on_click(cx.listener(|card, _, _, cx| {
            card.provider_open = !card.provider_open;
            cx.notify();
        })).child(trigger)
    }

    fn act(&mut self, action: CardAction, cx: &mut Context<Self>) {
        if self.busy { return; }
        match action {
            CardAction::Discard => {
                if let Some(saved) = self.saved.clone() {
                    self.restore_saved_fields(&saved, cx);
                } else {
                    cx.emit(Removed);
                }
                return;
            }
            CardAction::MarkRemoval => {
                if self.saved.is_some() {
                    self.pending_removal = true;
                    self.provider_open = false;
                    self.status = None;
                    cx.notify();
                }
                return;
            }
            CardAction::ConfirmRemoval if !self.pending_removal || self.saved.is_none() => return,
            CardAction::Test | CardAction::Save if self.pending_removal => return,
            _ => {}
        }
        if matches!(action, CardAction::Test | CardAction::Save) {
            self.finish_address_edit(cx);
        }
        let config = self.config(cx);
        if action == CardAction::Save && config.name.is_empty() {
            self.name_error = true;
            self.name.update(cx, |field, cx| field.set_invalid(true, cx));
            cx.notify();
            return;
        }
        if action != CardAction::ConfirmRemoval && let Ok(url) = url::Url::parse(&config.address)
            && (matches!(url.host_str(), Some("your-server" | "your-nas-ip"))
                || (config.username != "USERNAME" && url.path().trim_end_matches('/').ends_with("/remote.php/dav/files/USERNAME"))) {
            self.status = Some(UiMessage::new("dav.completeAddress"));
            cx.notify();
            return;
        }
        self.name_error = false;
        self.name.update(cx, |field, cx| field.set_invalid(false, cx));
        self.provider_open = false;
        self.busy = true;
        self.status = Some(UiMessage::new("dav.working"));
        let previous = self.saved.clone();
        let password = self.password.read(cx).content.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = if action == CardAction::Test {
                let candidate = config.clone();
                cx.background_executor().spawn(async move {
                    let key = candidate.key()?;
                    let same = previous.as_ref().map(Config::key).transpose()?.as_ref() == Some(&key);
                    let password = if same && password.is_empty() { candidate.password()? } else { password };
                    candidate.test(password)
                }).await
            } else {
                let next = (action != CardAction::ConfirmRemoval).then(|| config.clone());
                persist_cloud(previous, next, password, cx).await
            };
            let _ = this.update(cx, |card, cx| {
                card.busy = false;
                card.status = Some(match result {
                    Ok(()) if action == CardAction::ConfirmRemoval => { cx.emit(Removed); return; }
                    Ok(()) if action == CardAction::Save => {
                        card.restore_saved_fields(&config, cx);
                        card.saved = Some(config);
                        UiMessage::new("dav.saved")
                    }
                    Ok(()) => UiMessage::new("dav.connected"),
                    Err(error) => error.get_ref().and_then(|cause| cause.downcast_ref::<UiMessage>())
                        .cloned().unwrap_or_else(|| UiMessage::raw(error)),
                });
                cx.notify();
            });
        }).detach();
    }
}

fn labeled(label: &'static str, element: impl IntoElement, theme: &Theme) -> gpui::Div {
    div().min_w(px(0.)).flex_1().flex().flex_col().gap(px(4.))
        .child(div().text_size(px(13.)).text_color(theme.muted).child(label))
        .child(div().w_full().h(px(34.)).flex().items_center().child(element))
}

impl Render for CloudCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let locale = ToolbarLocale::current(cx);
        let theme = Theme::ui(cx);
        let viewport = window.viewport_size();
        let width = (content_width(viewport) - 38.).max(1.);
        let narrow = width < 420.;
        let column = if narrow { width } else { (width - 14.) / 2. };
        let row = || div().w_full().flex().gap(px(14.)).when(narrow, |el| el.flex_col());
        let preset = self.provider.preset();
        let password_hint = if self.saved.as_ref().is_some_and(|c| !c.username.is_empty()) { locale.app_text("dav.keepPassword") } else { "" };
        self.password.update(cx, |field, cx| field.set_placeholder(password_hint, cx));
        let title = self.saved.as_ref().map_or_else(|| locale.app_text("dav.newCloud").to_owned(), |c| c.name.clone());
        let input = |field: &Entity<TextField>, width| {
            if self.busy {
                let value = field.read(cx);
                let text = if value.password && !value.content.is_empty() { "••••••" } else { &value.content };
                readonly_input(text.to_owned(), width, &theme).into_any_element()
            } else { field.clone().into_any_element() }
        };
        let provider = if self.busy { readonly_input(self.provider.label(locale), column, &theme).into_any_element() }
            else { self.provider_control(column, viewport, locale, &theme, cx).into_any_element() };
        let fields = div().w_full().flex().flex_col().gap(px(12.)).p(px(16.))
            .child(labeled(locale.app_text("dav.name"), input(&self.name, width), &theme)
                .when(self.name_error, |el| el.child(div().text_sm().text_color(theme.danger).child(locale.app_text("dav.nameRequired")))))
            .child(row().child(labeled(locale.app_text("dav.type"), readonly_input("WebDAV", column, &theme), &theme))
                .child(labeled(locale.app_text("dav.provider"), provider, &theme)))
            .child(labeled(locale.app_text("dav.address"), input(&self.address, width), &theme)
                .when_some(preset, |el, (_, hint)| el.child(div().text_sm().text_color(theme.muted).child(locale.app_text(hint)))))
            .child(labeled(locale.app_text("dav.root"), input(&self.root, width), &theme))
            .child(row().child(labeled(locale.app_text("dav.user"), input(&self.user, column), &theme))
                .child(labeled(locale.app_text("dav.password"), input(&self.password, column), &theme)));
        let action_button = |action: CardAction, leading, kind, enabled| {
            let enabled = enabled && !self.busy;
            let label = action.label();
            button(label, locale.app_text(label), leading, if enabled { kind } else { ButtonKind::Disabled }, &theme)
                .when(enabled, |b| b.on_click(cx.listener(move |card, _, _, cx| card.act(action, cx))))
        };
        let dirty = self.has_edits(cx);
        let header = div().px(px(16.)).py(px(10.)).flex().gap(px(8.)).items_center().border_b_1().border_color(theme.border)
            .child(icon(IconName::Cloud, 17., theme.muted))
            .child(div().flex_1().min_w(px(0.)).truncate().font_weight(FontWeight::SEMIBOLD).child(title))
            .when(self.saved.is_some() && !self.pending_removal, |el| el.child(
                action_button(CardAction::MarkRemoval, Some(IconName::Trash2), ButtonKind::Ghost, true)));
        let actions = div().flex().flex_wrap().gap(px(8.)).items_center()
            .when(!self.pending_removal, |el| el.child(action_button(CardAction::Test, None, ButtonKind::Secondary, true)))
            .child(div().flex_1())
            .child(action_button(CardAction::Discard, None, ButtonKind::Secondary, dirty))
            .child(if self.pending_removal {
                action_button(CardAction::ConfirmRemoval, None, ButtonKind::Primary, true)
            } else {
                action_button(CardAction::Save, None, ButtonKind::Primary, dirty)
            });
        div().id("cloud-card").w_full().flex_none().rounded(px(10.)).border_1().border_color(theme.border)
            .bg(theme.surface).flex().flex_col().child(header)
            .child(if self.pending_removal {
                div().p(px(16.)).text_color(theme.warning).child(locale.app_text("dav.pendingRemoval")).into_any_element()
            } else { fields.into_any_element() })
            .child(div().flex().flex_col().gap(px(7.)).border_t_1().border_color(theme.border).px(px(16.)).py(px(10.))
                .child(actions)
                .when_some(self.status.as_ref(), |el, status| el.child(div().text_sm().child(status.render(locale)))))
    }
}

// A settings window can close while a keyring operation is in flight. Serialize edits
// across windows and read the latest list under the same guard before applying one card.
static CLOUD_EDIT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn persist_cloud(previous: Option<Config>, next: Option<Config>, password: String, cx: &mut AsyncApp) -> io::Result<()> {
    let _guard = CLOUD_EDIT.lock().await;
    let entries = dav::workspaces();
    let old_key = previous.as_ref().map(Config::key).transpose()?;
    let new_key = next.as_ref().map(Config::key).transpose()?;
    let old_index = previous.as_ref().map(|old| entries.iter().position(|(_, c)| c == old)
        .ok_or_else(|| io::Error::other(UiMessage::new("dav.changed")))).transpose()?;
    if let Some(key) = &new_key {
        for (index, (_, config)) in entries.iter().enumerate() {
            if Some(index) != old_index && config.key()? == *key {
                return Err(io::Error::other(UiMessage::new("dav.duplicateCloud")));
            }
        }
    }

    let mut configs: Vec<_> = entries.into_iter().map(|(_, c)| c).collect();
    match (old_index, next.as_ref()) {
        (Some(index), Some(new)) => configs[index] = new.clone(),
        (Some(index), None) => { configs.remove(index); }
        (None, Some(new)) => configs.push(new.clone()),
        (None, None) => return Ok(()),
    }
    let mut edits = Vec::new();
    if let Some(config) = next && !config.username.is_empty() && (!password.is_empty() || old_key != new_key) {
        edits.push((config, Some(password)));
    }
    if old_key != new_key && let Some(config) = previous && !config.username.is_empty() {
        edits.push((config, None));
    }
    let undo = if edits.is_empty() { Vec::new() } else {
        cx.background_executor().spawn(async move {
            let mut undo = Vec::new();
            for (config, new_secret) in edits {
                let result = config.stored_password().and_then(|old_secret| {
                    if old_secret != new_secret {
                        write_secret(&config, new_secret.as_deref())?;
                        undo.push((config, old_secret));
                    }
                    Ok(())
                });
                if let Err(error) = result { return Err(restore_credentials(undo, error)); }
            }
            Ok::<_, io::Error>(undo)
        }).await?
    };
    if let Err(error) = cx.update(|cx| Settings::set_webdav(cx, configs)) {
        return Err(cx.background_executor().spawn(async move { restore_credentials(undo, error) }).await);
    }
    Ok(())
}

fn write_secret(config: &Config, value: Option<&str>) -> io::Result<()> {
    match value {
        Some(password) => config.store_password(password),
        None => config.forget_password(),
    }
}

fn restore_credentials(undo: Vec<(Config, Option<String>)>, mut error: io::Error) -> io::Error {
    for (config, secret) in undo.into_iter().rev() {
        if let Err(restore) = write_secret(&config, secret.as_deref()) {
            error = io::Error::other(format!("{error}；恢复原凭据失败：{restore}"));
        }
    }
    error
}
