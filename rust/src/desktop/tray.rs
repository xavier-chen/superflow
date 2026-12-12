use anyhow::{Context, Result, bail};
use std::sync::Arc;

#[derive(Clone, Copy)]
pub enum Action {
    Open,
    Toggle,
    Local,
    StopScreen,
    Quit,
    #[cfg(target_os = "linux")]
    Available(bool),
}

type Dispatch = Arc<dyn Fn(Action) + Send + Sync>;

pub fn icon() -> Result<Vec<u8>> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(include_bytes!(
        "../../../docs/assets/app-icon.png"
    )));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info()?;
    let mut source = vec![
        0;
        reader
            .output_buffer_size()
            .context("invalid application icon size")?
    ];
    let info = reader.next_frame(&mut source)?;
    let channels = match info.color_type {
        png::ColorType::Rgba => 4,
        png::ColorType::Rgb => 3,
        _ => bail!("unknown application icon format"),
    };
    let w = info.width as usize;
    let h = info.height as usize;
    let mut rgba = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32 {
        for x in 0..32 {
            let at = ((y * h / 32) * w + x * w / 32) * channels;
            rgba.extend_from_slice(&source[at..at + 3]);
            rgba.push(if channels == 4 { source[at + 3] } else { 255 });
        }
    }
    Ok(rgba)
}

#[cfg(target_os = "linux")]
pub struct Tray {
    _handle: ksni::Handle<Item>,
    _runtime: tokio::runtime::Runtime,
}

#[cfg(target_os = "linux")]
impl Tray {
    pub fn start(dispatch: Dispatch, chinese: bool) -> Result<Self> {
        use ksni::TrayMethods as _;
        let mut data = icon()?;
        for pixel in data.as_chunks_mut::<4>().0 {
            pixel.rotate_right(1);
        }
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()?;
        let handle = runtime.block_on(
            Item {
                dispatch,
                chinese,
                data,
            }
            .assume_sni_available(true)
            .spawn(),
        )?;
        Ok(Self {
            _handle: handle,
            _runtime: runtime,
        })
    }
}

#[cfg(target_os = "linux")]
struct Item {
    dispatch: Dispatch,
    chinese: bool,
    data: Vec<u8>,
}

#[cfg(target_os = "linux")]
impl ksni::Tray for Item {
    fn id(&self) -> String {
        "SuperFlow".into()
    }
    fn title(&self) -> String {
        "SuperFlow".into()
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        (self.dispatch)(Action::Open);
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        vec![ksni::Icon {
            width: 32,
            height: 32,
            data: self.data.clone(),
        }]
    }
    fn watcher_online(&self) {
        (self.dispatch)(Action::Available(true));
    }
    fn watcher_offline(&self, _: ksni::OfflineReason) -> bool {
        (self.dispatch)(Action::Available(false));
        true
    }
    fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
        const ACTIONS: [(Action, &str, &str); 5] = [
            (Action::Open, "Open SuperFlow", "打开 SuperFlow"),
            (Action::Toggle, "Start or pause sharing", "开始或暂停共享"),
            (Action::Local, "Return to this device", "返回本机"),
            (Action::StopScreen, "Stop screen share", "停止画面共享"),
            (Action::Quit, "Quit", "退出"),
        ];
        ACTIONS
            .into_iter()
            .map(|(action, en, zh)| {
                ksni::menu::StandardItem {
                    label: if self.chinese { zh } else { en }.into(),
                    activate: Box::new(move |state: &mut Self| (state.dispatch)(action)),
                    ..Default::default()
                }
                .into()
            })
            .collect()
    }
}

#[cfg(not(target_os = "linux"))]
pub struct Tray {
    _native: tray_icon::TrayIcon,
}

#[cfg(not(target_os = "linux"))]
impl Tray {
    pub fn start(dispatch: Dispatch, chinese: bool) -> Result<Self> {
        use tray_icon::{
            Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
            menu::{Menu, MenuEvent, MenuItem},
        };
        let menu = Menu::new();
        let open = MenuItem::with_id(
            "open",
            if chinese {
                "打开 SuperFlow"
            } else {
                "Open SuperFlow"
            },
            true,
            None,
        );
        let toggle = MenuItem::with_id(
            "toggle",
            if chinese {
                "开始或暂停共享"
            } else {
                "Start or pause sharing"
            },
            true,
            None,
        );
        let quit = MenuItem::with_id("quit", if chinese { "退出" } else { "Quit" }, true, None);
        let local = MenuItem::with_id(
            "local",
            if chinese {
                "返回本机"
            } else {
                "Return to this device"
            },
            true,
            None,
        );
        let stop = MenuItem::with_id(
            "stop screen",
            if chinese {
                "停止画面共享"
            } else {
                "Stop screen share"
            },
            true,
            None,
        );
        menu.append_items(&[&open, &toggle, &local, &stop, &quit])?;
        let menu_action = dispatch.clone();
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            match event.id.as_ref() {
                "open" => menu_action(Action::Open),
                "toggle" => menu_action(Action::Toggle),
                "local" => menu_action(Action::Local),
                "stop screen" => menu_action(Action::StopScreen),
                "quit" => menu_action(Action::Quit),
                _ => {}
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                dispatch(Action::Open);
            }
        }));
        let mut rgba = icon()?;
        if cfg!(target_os = "macos") {
            for pixel in rgba.as_chunks_mut::<4>().0 {
                if pixel[0] < 120 {
                    pixel[3] = 0;
                }
                pixel[..3].fill(0);
            }
        }
        let icon = Icon::from_rgba(rgba, 32, 32)?;
        let builder = TrayIconBuilder::new().with_tooltip("SuperFlow");
        #[cfg(target_os = "macos")]
        let builder = builder.with_icon_templated(icon);
        #[cfg(target_os = "windows")]
        let builder = builder.with_icon(icon);
        let native = builder
            .with_menu_on_left_click(false)
            .with_menu(Box::new(menu))
            .build()?;
        Ok(Self { _native: native })
    }
}
