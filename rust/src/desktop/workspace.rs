use super::{
    ACCENT, BACKGROUND, BORDER, Desktop, INK, LIVE, Mode, PAPER, Page, Profile, SECONDARY, Screen,
    appearance::{HOVER, Icon, SIDEBAR, TINT, emphasis},
    card, media, rate,
};
use eframe::egui::{
    self, Align, Align2, Color32, CursorIcon, FontId, Layout, Rect, RichText, Sense, Stroke,
    StrokeKind, Ui, UiBuilder, Vec2, pos2, vec2,
};

impl Desktop {
    pub(super) fn shell(&mut self, ui: &mut Ui) {
        let bounds = ui.available_rect_before_wrap();
        ui.painter().rect_filled(bounds, 0, BACKGROUND);
        let compact = bounds.width() < 850.0;
        let rail = if compact {
            66.0
        } else {
            (bounds.width() * 0.205).clamp(196.0, 230.0)
        };
        let (sidebar, mut content) = bounds.split_left_right_at_x(bounds.left() + rail);
        ui.painter().rect_filled(sidebar, 0, SIDEBAR);
        let pad = if compact { 12.0 } else { 18.0 };
        let mut nav = ui.new_child(
            UiBuilder::new()
                .id_salt("sidebar")
                .max_rect(sidebar.shrink2(vec2(pad, 20.0))),
        );
        self.navigation(&mut nav, compact);
        let short = bounds.height() < 600.0;
        let x = if compact {
            20.0
        } else {
            (bounds.width() * 0.035).min(42.0)
        };
        content = content.shrink2(vec2(x, if short { 16.0 } else { 26.0 }));
        let (body, footer) =
            content.split_top_bottom_at_y(content.bottom() - if short { 29.0 } else { 38.0 });
        let mut main = ui.new_child(UiBuilder::new().id_salt("content").max_rect(body));
        main.shrink_clip_rect(body.expand(1.0));
        if self.profile.is_none() {
            main.set_max_width(body.width().min(636.0));
            main.add_space((body.height() - 465.).clamp(0., 60.));
            self.setup(&mut main);
            main.add_space(if short { 0.0 } else { 8.0 });
            self.language(&mut main);
        } else {
            self.header(&mut main, short);
            if self.page == Page::Workspace {
                self.overview(&mut main, short);
            } else {
                egui::ScrollArea::vertical()
                    .id_salt(self.page_name(self.page))
                    .auto_shrink([false, false])
                    .show(&mut main, |ui| match self.page {
                        Page::Devices => self.devices(ui),
                        Page::Input => self.input_settings(ui),
                        Page::Audio => self.audio(ui),
                        Page::Settings => self.preferences(ui),
                        Page::Workspace => unreachable!(),
                    });
            }
        }
        let mut bottom = ui.new_child(
            UiBuilder::new()
                .id_salt("footer")
                .max_rect(footer)
                .layout(Layout::left_to_right(Align::Center)),
        );
        if let Some((error, status)) = &self.status {
            let color = if *error {
                Color32::from_rgb(159, 59, 39)
            } else {
                LIVE
            };
            bottom
                .add(egui::Label::new(RichText::new(status).color(color).size(13.0)).truncate())
                .on_hover_text(status);
        } else if self.profile.is_some() {
            bottom.label(
                RichText::new("Ctrl + Alt + Esc")
                    .font(emphasis(12.0))
                    .color(ACCENT),
            );
            bottom.label(
                RichText::new(self.text("Return to this computer", "返回本机"))
                    .size(12.0)
                    .color(SECONDARY),
            );
            if self.tray_ready {
                bottom.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let hint = if cfg!(target_os = "macos") {
                        self.text("Reopen from the menu bar", "从菜单栏重新打开")
                    } else {
                        self.text("Reopen from the system tray", "从系统托盘重新打开")
                    };
                    ui.label(RichText::new(hint).size(12.0).color(SECONDARY));
                });
            }
        }
    }

    fn page_name(&self, page: Page) -> &'static str {
        match page {
            Page::Workspace => self.text("Overview", "概览"),
            Page::Devices => self.text("Devices", "设备"),
            Page::Audio => self.text("Audio & microphone", "声音与麦克风"),
            Page::Input => self.text("Input & clipboard", "键鼠与剪贴板"),
            Page::Settings => self.text("Settings", "设置"),
        }
    }

    pub(super) fn navigate(&mut self, page: Page) {
        if page == Page::Audio && self.page != Page::Audio {
            self.audio_draft = self.profile.as_ref().map(|p| p.audio.clone());
        }
        if self.page != page {
            self.status = None;
        }
        self.page = page;
    }

    fn navigation(&mut self, ui: &mut Ui, compact: bool) {
        let short = ui.available_height() < 560.0;
        let area = ui.max_rect();
        ui.spacing_mut().item_spacing.y = 4.0;
        let (brand, _) = ui.allocate_exact_size(
            vec2(ui.available_width(), if short { 42.0 } else { 58.0 }),
            Sense::hover(),
        );
        let logo = Rect::from_center_size(
            pos2(
                if compact {
                    brand.center().x
                } else {
                    brand.left() + 15.0
                },
                brand.center().y,
            ),
            Vec2::splat(30.0),
        );
        ui.painter().image(
            self.logo.id(),
            logo,
            Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
            PAPER,
        );
        if !compact {
            ui.painter().text(
                logo.right_center() + vec2(8., 0.),
                Align2::LEFT_CENTER,
                "SuperFlow",
                emphasis(20.0),
                INK,
            );
        }
        if self.profile.is_some() {
            for (heading, links) in [
                (
                    self.text("Workspace", "工作区"),
                    [
                        (Icon::Home, Page::Workspace),
                        (Icon::Display, Page::Devices),
                    ],
                ),
                (
                    self.text("Sharing", "共享"),
                    [(Icon::Sound, Page::Audio), (Icon::Keyboard, Page::Input)],
                ),
            ] {
                ui.add_space(if short { 10.0 } else { 22.0 });
                if !compact {
                    ui.label(RichText::new(heading).size(12.0).color(SECONDARY));
                    ui.add_space(5.0);
                }
                for (icon, page) in links {
                    if nav_item(ui, icon, self.page_name(page), self.page == page, compact) {
                        self.navigate(page);
                    }
                }
            }
            if nav_item(
                ui,
                Icon::Layout,
                self.text("Screen layout", "屏幕布局"),
                self.layout.is_some(),
                compact,
            ) {
                self.open_layout();
            }
            ui.add_space(if short { 5.0 } else { 17.0 });
            ui.separator();
            ui.add_space(if short { 5.0 } else { 12.0 });
            if nav_item(
                ui,
                Icon::Settings,
                self.page_name(Page::Settings),
                self.page == Page::Settings,
                compact,
            ) {
                self.navigate(Page::Settings);
            }
        }
        if !compact {
            let y = area.bottom() - 35.0;
            ui.painter()
                .hline(area.x_range(), y, Stroke::new(1., BORDER));
            ui.painter().text(
                area.left_bottom() - vec2(0., 6.),
                Align2::LEFT_BOTTOM,
                concat!("SuperFlow  ", env!("CARGO_PKG_VERSION")),
                FontId::proportional(12.),
                SECONDARY,
            );
        }
    }

    fn header(&mut self, ui: &mut Ui, short: bool) {
        let running = self.engine.is_some();
        let can_add = self.profile.as_ref().is_some_and(|p| p.mode == Mode::Hub);
        let title = self.page_name(self.page);
        ui.allocate_ui_with_layout(
            vec2(ui.available_width(), if short { 44. } else { 58. }),
            Layout::left_to_right(Align::Center),
            |ui| {
                ui.label(RichText::new(title).font(emphasis(if short { 23.0 } else { 26.0 })));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    let (icon, label) = if running {
                        (Icon::Pause, self.text("Pause sharing", "暂停共享"))
                    } else {
                        (Icon::Play, self.text("Start sharing", "开始共享"))
                    };
                    if action(ui, icon, label, true) {
                        self.toggle(ui.ctx());
                    }
                    if can_add
                        && matches!(self.page, Page::Workspace | Page::Devices)
                        && action(ui, Icon::Plus, self.text("Add device", "添加设备"), false)
                    {
                        self.invite = true;
                    }
                });
            },
        );
        ui.add_space(if short { 4.0 } else { 15.0 });
    }

    fn open_layout(&mut self) {
        self.layout = self.profile.as_ref().map(|profile| profile.screens.clone());
    }

    pub(super) fn live_layout(&self) -> Option<&[Screen; 2]> {
        let profile = self.profile.as_ref()?;
        if profile.mode != Mode::Node || profile.screens.len() != 1 {
            return None;
        }
        self.engine.as_ref()?.node_layout.as_ref()
    }

    fn overview(&mut self, ui: &mut Ui, short: bool) {
        let remaining = ui.available_height();
        let row_height = (remaining * 0.081).clamp(33., 48.);
        let features = 3.0 * row_height + if short { 54. } else { 78. };
        let height = (remaining - features).min(440.);
        let (panel, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        ui.painter()
            .rect(panel, 9, PAPER, Stroke::new(1., BORDER), StrokeKind::Inside);
        let content = panel.shrink2(vec2(if short { 14. } else { 20. }, 0.));
        let (top, rest) =
            content.split_top_bottom_at_y(panel.top() + if short { 46. } else { 58. });
        let (map, stats) =
            rest.split_top_bottom_at_y(panel.bottom() - if short { 42. } else { 55. });
        let mut tools = ui.new_child(
            UiBuilder::new()
                .max_rect(top)
                .layout(Layout::left_to_right(Align::Center)),
        );
        tools.label(RichText::new(self.text("Device layout", "设备布局")).font(emphasis(15.)));
        tools.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let label = if self.live_layout().is_some() {
                self.text("View layout", "查看布局")
            } else {
                self.text("Arrange screens", "调整布局")
            };
            if tool_button(ui, Icon::Layout, label) {
                self.open_layout();
            }
            if let Some(peer) = self
                .engine
                .as_ref()
                .and_then(|engine| engine.peers.first())
                .cloned()
            {
                self.media_actions(ui, &peer);
            }
        });
        let profile = self.profile.as_ref().expect("workspace requires a profile");
        if let Some(peer) = self.board(ui, map.shrink2(vec2(0., 4.)), profile)
            && let Some(engine) = &mut self.engine
        {
            let result = engine.focus(&peer);
            self.set_status(result);
        }
        self.statistics(ui, stats);
        ui.add_space(if short { 3. } else { 16. });
        ui.label(RichText::new(self.text("Shared features", "共享功能")).font(emphasis(15.)));
        ui.add_space(if short { 0. } else { 4. });
        self.features(ui, row_height);
    }

    fn media_actions(&mut self, ui: &mut Ui, peer: &str) {
        if tool_button(ui, Icon::Windows, self.text("Remote windows", "远端窗口")) {
            self.media_picker = Some(media::Picker::new(peer.to_owned(), false));
        }
        if self.media_share.is_some() {
            if tool_button(ui, Icon::Stop, self.text("Stop screen", "停止画面共享")) {
                self.stop_screen();
            }
        } else if cfg!(any(target_os = "linux", target_os = "macos"))
            && tool_button(ui, Icon::Share, self.text("Share screen", "共享画面"))
        {
            self.media_picker = Some(media::Picker::new(peer.to_owned(), true));
        }
    }

    fn features(&mut self, ui: &mut Ui, row_height: f32) {
        let Some(profile) = self.profile.as_ref() else {
            return;
        };
        let enabled = |on| {
            if on {
                self.text("On", "已开启")
            } else {
                self.text("Off", "已关闭")
            }
        };
        let input = if self
            .engine
            .as_ref()
            .is_some_and(|e| e.input_warning.is_some())
        {
            self.text("Check permissions", "请检查权限")
        } else {
            enabled(profile.input)
        };
        let audio = &profile.audio;
        let sound = if [
            &audio.send_system,
            &audio.play_system,
            &audio.send_microphone,
            &audio.play_microphone,
        ]
        .iter()
        .all(|route| route.is_empty())
        {
            self.text("No audio routes configured", "未配置音频路由")
        } else {
            self.text("Configured", "已配置")
        };
        let rows = [
            (
                Icon::Keyboard,
                self.text("Keyboard and mouse", "键盘和鼠标"),
                input,
                Page::Input,
            ),
            (Icon::Sound, self.page_name(Page::Audio), sound, Page::Audio),
            (
                Icon::Clipboard,
                self.text("Text clipboard", "文本剪贴板"),
                enabled(profile.clipboard),
                Page::Input,
            ),
        ];
        ui.spacing_mut().item_spacing.y = 0.;
        for (icon, name, state, page) in rows {
            let (row, response) =
                ui.allocate_exact_size(vec2(ui.available_width(), row_height), Sense::click());
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, name));
            let painter = ui.painter();
            if response.hovered() || response.has_focus() {
                painter.rect_filled(row, 5, SIDEBAR);
            }
            let left = row.left_center();
            let right = row.right_center();
            icon.draw(painter, left + vec2(11., 0.), 19., INK);
            painter.text(
                left + vec2(32., 0.),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(14.),
                INK,
            );
            painter.text(
                right - vec2(35., 0.),
                Align2::RIGHT_CENTER,
                state,
                FontId::proportional(13.),
                SECONDARY,
            );
            Icon::Arrow.draw(painter, right - vec2(12., 0.), 16., ACCENT);
            painter.hline(row.x_range(), row.bottom(), Stroke::new(1., BORDER));
            if response.on_hover_cursor(CursorIcon::PointingHand).clicked() {
                self.navigate(page);
            }
        }
    }

    fn statistics(&self, ui: &Ui, area: Rect) {
        let p = ui.painter();
        p.hline(area.x_range(), area.top(), Stroke::new(1., BORDER));
        let online = self.engine.as_ref().map_or(0, |engine| engine.peers.len());
        let state = match (self.engine.is_some(), online, self.chinese) {
            (false, _, _) => self.text("Sharing paused", "共享已暂停").to_owned(),
            (true, 0, _) => self.text("Waiting for devices", "等待设备连接").to_owned(),
            (true, n, true) => format!("{n} 台设备在线"),
            (true, 1, false) => "1 device online".to_owned(),
            (true, n, false) => format!("{n} devices online"),
        };
        let live = online > 0;
        p.circle_filled(
            area.left_center() + vec2(5., 0.),
            3.5,
            if live { LIVE } else { SECONDARY },
        );
        p.text(
            area.left_center() + vec2(18., 0.),
            Align2::LEFT_CENTER,
            state,
            FontId::proportional(13.),
            SECONDARY,
        );
        let Some(engine) = self.engine.as_ref().filter(|e| !e.stats.is_empty()) else {
            return;
        };
        let (mut latency, mut tx, mut rx) = (0., 0., 0.);
        for stat in engine.stats.values() {
            latency += stat.latency();
            tx += stat.send_rate;
            rx += stat.receive_rate;
        }
        let avg = latency / engine.stats.len() as f64;
        let traffic = format!("↑ {}     ↓ {}", rate(tx), rate(rx));
        let bandwidth = p.text(
            area.right_center() - vec2(3., 0.),
            Align2::RIGHT_CENTER,
            traffic,
            FontId::proportional(13.),
            ACCENT,
        );
        let label = self.text("Avg. RTT", "平均延迟");
        p.text(
            bandwidth.left_center() - vec2(25., 0.),
            Align2::RIGHT_CENTER,
            format!("{label}   {avg:.1} ms"),
            FontId::proportional(13.),
            SECONDARY,
        );
    }

    fn board(&self, ui: &Ui, rect: Rect, profile: &Profile) -> Option<String> {
        let screens = self
            .live_layout()
            .map_or(profile.screens.as_slice(), |pair| pair);
        let first = screens.first()?;
        let (mut left, mut right, mut top, mut bottom) = (first.x, first.x, first.y, first.y);
        for screen in screens {
            left = left.min(screen.x);
            right = right.max(screen.x);
            top = top.min(screen.y);
            bottom = bottom.max(screen.y);
        }
        let cols = (i64::from(right) - i64::from(left) + 1) as f32;
        let rows = (i64::from(bottom) - i64::from(top) + 1) as f32;
        let dx = (rect.width() / cols).min(267.);
        let dy = (rect.height() / rows).min(100.);
        if dx < 45. || dy < 32. {
            ui.painter().text(
                rect.center(),
                Align2::CENTER_CENTER,
                self.text(
                    "Open Arrange screens to see the full layout",
                    "打开调整布局查看全部设备",
                ),
                FontId::proportional(14.),
                SECONDARY,
            );
            return None;
        }
        let mut focused = None;
        for screen in screens {
            let column = (i64::from(screen.x) - i64::from(left)) as f32;
            let row = (i64::from(screen.y) - i64::from(top)) as f32;
            let center = rect.center()
                + vec2(
                    (column - (cols - 1.) / 2.) * dx,
                    (row - (rows - 1.) / 2.) * dy,
                );
            let tile = Rect::from_center_size(center, vec2(dx - 12., dy - 10.));
            let local = screen.name == profile.name;
            let connected = self
                .engine
                .as_ref()
                .is_some_and(|e| e.peers.contains(&screen.name));
            let can_focus = profile.input
                && (local || connected)
                && self
                    .engine
                    .as_ref()
                    .is_some_and(|e| e.input_warning.is_none());
            let sense = if can_focus {
                Sense::click()
            } else {
                Sense::hover()
            };
            let response = ui.interact(
                tile,
                ui.make_persistent_id(("computer", &screen.name)),
                sense,
            );
            response.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, can_focus, &screen.name)
            });
            let edge = if response.hovered() && can_focus {
                ACCENT
            } else if local {
                Color32::from_rgb(106, 149, 125)
            } else {
                BORDER
            };
            let p = ui.painter_at(tile);
            p.rect(
                tile,
                8,
                if local { TINT } else { PAPER },
                Stroke::new(1., edge),
                StrokeKind::Inside,
            );
            let tall = tile.height() >= 52.;
            let mut text_left = tile.left() + 9.;
            if tile.width() >= 175. && tall {
                let icon = if local { Icon::Laptop } else { Icon::Display };
                let point = tile.left_center() + vec2(32., 0.);
                let fill = if local {
                    Color32::from_rgb(217, 233, 222)
                } else {
                    SIDEBAR
                };
                p.rect_filled(Rect::from_center_size(point, Vec2::splat(36.)), 8, fill);
                icon.draw(&p, point, 20., ACCENT);
                text_left = tile.left() + 62.;
            }
            let name_y = center.y - if tall { 10. } else { 0. };
            let name_box = Rect::from_min_max(
                pos2(text_left, name_y - 10.),
                pos2(tile.right() - 8., name_y + 10.),
            );
            device_name(&p, name_box, &screen.name, if tall { 14. } else { 12. });
            if tall && tile.width() > 105. {
                let state = if local {
                    self.text("This computer", "本机")
                } else if connected {
                    self.text("Connected", "已连接")
                } else {
                    self.text("Offline", "离线")
                };
                let line = pos2(text_left + 3., center.y + 11.);
                p.circle_filled(
                    line,
                    3.,
                    if local || connected {
                        LIVE
                    } else {
                        Color32::from_gray(181)
                    },
                );
                p.text(
                    line + vec2(10., 0.),
                    Align2::LEFT_CENTER,
                    state,
                    FontId::proportional(12.),
                    SECONDARY,
                );
            }
            let response = if can_focus {
                response.on_hover_cursor(CursorIcon::PointingHand)
            } else {
                response
            };
            if response
                .on_hover_ui(|ui| {
                    ui.label(&screen.name);
                    if let Some(stats) =
                        self.engine.as_ref().and_then(|e| e.stats.get(&screen.name))
                    {
                        ui.label(format!(
                            "{} {:.1} ms",
                            self.text("Round trip", "往返延迟"),
                            stats.latency()
                        ));
                        ui.label(format!(
                            "↑ {}   ↓ {}",
                            rate(stats.send_rate),
                            rate(stats.receive_rate)
                        ));
                    }
                })
                .clicked()
            {
                focused = Some(screen.name.clone());
            }
        }
        focused
    }

    fn devices(&mut self, ui: &mut Ui) {
        let Some(profile) = &self.profile else {
            return;
        };
        let local = profile.name.clone();
        let mut devices: Vec<_> = profile.screens.iter().map(|s| s.name.clone()).collect();
        if let Some(engine) = &self.engine {
            for peer in &engine.peers {
                if !devices.contains(peer) {
                    devices.push(peer.clone());
                }
            }
        }
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            for (index, name) in devices.iter().enumerate() {
                if index > 0 {
                    ui.separator();
                }
                let connected = self.engine.as_ref().is_some_and(|e| e.peers.contains(name));
                let status = if *name == local {
                    self.text("This computer", "本机")
                } else if connected {
                    self.text("Connected", "已连接")
                } else {
                    self.text("Offline", "离线")
                };
                ui.allocate_ui_with_layout(
                    vec2(ui.available_width(), 54.),
                    Layout::right_to_left(Align::Center),
                    |ui| {
                        if connected {
                            self.media_actions(ui, name);
                        }
                        let (row, response) =
                            ui.allocate_exact_size(vec2(ui.available_width(), 54.), Sense::hover());
                        let icon = if *name == local {
                            Icon::Laptop
                        } else {
                            Icon::Display
                        };
                        icon.draw(ui.painter(), row.left_center() + vec2(14., 0.), 21., ACCENT);
                        let text =
                            Rect::from_min_max(row.left_top() + vec2(38., 5.), row.right_center());
                        device_name(ui.painter(), text, name, 14.);
                        ui.painter().text(
                            text.left_bottom() + vec2(0., 10.),
                            Align2::LEFT_CENTER,
                            status,
                            FontId::proportional(12.),
                            SECONDARY,
                        );
                        response.on_hover_text(name);
                    },
                );
            }
        });
    }
}

pub(super) fn device_name(p: &egui::Painter, rect: Rect, name: &str, size: f32) {
    let mut job = egui::text::LayoutJob::simple_singleline(name.to_owned(), emphasis(size), INK);
    job.wrap = egui::text::TextWrapping::truncate_at_width(rect.width().max(1.));
    let label = p.layout_job(job);
    let origin = rect.left_center() - vec2(0., label.size().y / 2.);
    p.galley(origin, label, INK);
}

fn nav_item(ui: &mut Ui, icon: Icon, label: &str, selected: bool, compact: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 40.), Sense::click());
    response.widget_info(|| egui::WidgetInfo::selected(egui::Role::Button, true, selected, label));
    let p = ui.painter();
    if selected || response.hovered() || response.has_focus() {
        p.rect_filled(rect, 6, if selected { PAPER } else { HOVER });
    }
    let center = if compact {
        rect.center()
    } else {
        rect.left_center() + vec2(20., 0.)
    };
    icon.draw(p, center, 18., INK);
    if !compact {
        p.text(
            center + vec2(19., 0.),
            Align2::LEFT_CENTER,
            label,
            emphasis(14.),
            INK,
        );
    }
    let response = if compact {
        response.on_hover_text(label)
    } else {
        response
    };
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn action(ui: &mut Ui, icon: Icon, label: &str, primary: bool) -> bool {
    let text_color = if primary { PAPER } else { INK };
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), emphasis(14.), text_color);
    let (rect, response) = ui.allocate_exact_size(vec2(text.size().x + 50., 38.), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    let active = response.hovered() || response.has_focus();
    let fill = match (primary, active) {
        (true, true) => INK,
        (true, false) => ACCENT,
        (false, true) => SIDEBAR,
        (false, false) => PAPER,
    };
    let border = if primary {
        Stroke::NONE
    } else {
        Stroke::new(1., BORDER)
    };
    ui.painter().rect(rect, 6, fill, border, StrokeKind::Inside);
    icon.draw(
        ui.painter(),
        rect.left_center() + vec2(20., 0.),
        16.,
        text_color,
    );
    ui.painter().galley(
        rect.left_center() + vec2(36., -text.size().y / 2.),
        text,
        text_color,
    );
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}

fn tool_button(ui: &mut Ui, icon: Icon, label: &str) -> bool {
    let text = ui
        .painter()
        .layout_no_wrap(label.to_owned(), emphasis(13.), ACCENT);
    let (rect, response) = ui.allocate_exact_size(vec2(text.size().x + 35., 30.), Sense::click());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, label));
    if response.hovered() || response.has_focus() {
        ui.painter().rect_filled(rect, 5, SIDEBAR);
    }
    icon.draw(
        ui.painter(),
        rect.left_center() + vec2(14., 0.),
        16.,
        ACCENT,
    );
    ui.painter().galley(
        rect.left_center() + vec2(28., -text.size().y / 2.),
        text,
        ACCENT,
    );
    response.on_hover_cursor(CursorIcon::PointingHand).clicked()
}
