use oblivion_one::private_config::{PrivateConfigError, PrivateConfigFile};
use serde::Deserialize;

const CONFIG_FILE: &str = "hot-corners.json";
const CONFIG_LIMIT: usize = 16 * 1024;
const DWELL_NS: u64 = 250_000_000;
const CORNER_SIZE: i64 = 4;

type OutputRegion = (i32, i32, u32, u32);

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum HotCornerAction {
    WorkspaceOverview,
    AppExpose,
    ShowDesktop,
    Application {
        app_id: String,
        command: Vec<String>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Corner {
    output: OutputRegion,
    right: bool,
    bottom: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct HotCorners {
    top_left: Option<HotCornerAction>,
    top_right: Option<HotCornerAction>,
    bottom_left: Option<HotCornerAction>,
    bottom_right: Option<HotCornerAction>,
    #[serde(skip)]
    corner: Option<Corner>,
    #[serde(skip)]
    deadline_ns: Option<u64>,
}

impl HotCorners {
    pub(crate) fn load() -> Self {
        let result = PrivateConfigFile::from_environment(CONFIG_FILE)
            .and_then(|file| file.read_bytes(CONFIG_LIMIT))
            .and_then(|bytes| {
                let settings: Self =
                    serde_json::from_slice(&bytes).map_err(|_| PrivateConfigError::Invalid)?;
                for action in [
                    &settings.top_left,
                    &settings.top_right,
                    &settings.bottom_left,
                    &settings.bottom_right,
                ] {
                    if let Some(HotCornerAction::Application { app_id, command }) = action
                        && (app_id.trim().is_empty()
                            || command
                                .first()
                                .is_none_or(|program| program.trim().is_empty())
                            || command.iter().any(|arg| arg.contains('\0')))
                    {
                        return Err(PrivateConfigError::Invalid);
                    }
                }
                Ok(settings)
            });
        match result {
            Ok(settings) => settings,
            Err(PrivateConfigError::Missing) => Self::default(),
            Err(error) => {
                eprintln!("native input: ignoring {CONFIG_FILE}: {error:?}");
                Self::default()
            }
        }
    }

    pub(crate) fn enabled(&self) -> bool {
        self.top_left.is_some()
            || self.top_right.is_some()
            || self.bottom_left.is_some()
            || self.bottom_right.is_some()
    }

    pub(crate) fn deadline_ns(&self) -> Option<u64> {
        self.deadline_ns
    }

    pub(crate) fn cancel(&mut self) {
        self.deadline_ns = None;
    }

    fn action(&self, corner: Corner) -> Option<&HotCornerAction> {
        match (corner.right, corner.bottom) {
            (false, false) => self.top_left.as_ref(),
            (true, false) => self.top_right.as_ref(),
            (false, true) => self.bottom_left.as_ref(),
            (true, true) => self.bottom_right.as_ref(),
        }
    }

    pub(crate) fn observe_motion(
        &mut self,
        (x, y): (f64, f64),
        primary: OutputRegion,
        secondary: &[OutputRegion],
        now_ns: u64,
        eligible: bool,
    ) {
        let corner = corner_at(x, y, primary, secondary);
        if corner != self.corner {
            self.corner = corner;
            self.deadline_ns = corner
                .filter(|corner| eligible && self.action(*corner).is_some())
                .map(|_| now_ns.saturating_add(DWELL_NS));
        } else if !eligible {
            self.cancel();
        }
    }

    pub(crate) fn take_action(
        &mut self,
        now_ns: u64,
        (x, y): (f64, f64),
        primary: OutputRegion,
        secondary: &[OutputRegion],
    ) -> Option<HotCornerAction> {
        if self.deadline_ns? > now_ns {
            return None;
        }
        self.cancel();
        let corner = self.corner?;
        if corner_at(x, y, primary, secondary) != Some(corner) {
            return None;
        }
        self.action(corner).cloned()
    }
}

fn contains((left, top, width, height): OutputRegion, x: i64, y: i64) -> bool {
    let (left, top) = (i64::from(left), i64::from(top));
    (left..left + i64::from(width)).contains(&x) && (top..top + i64::from(height)).contains(&y)
}

fn corner_at(x: f64, y: f64, primary: OutputRegion, secondary: &[OutputRegion]) -> Option<Corner> {
    let (x, y) = (x.floor() as i64, y.floor() as i64);
    let outputs = || std::iter::once(primary).chain(secondary.iter().copied());
    let output = outputs().find(|region| contains(*region, x, y))?;
    let (left, top, width, height) = output;
    let (left, top) = (i64::from(left), i64::from(top));
    let (width, height) = (i64::from(width), i64::from(height));
    let (right, bottom) = (left + width - 1, top + height - 1);
    let edge = |offset: i64, size: i64| {
        let threshold = CORNER_SIZE.min(size / 2);
        if offset < threshold {
            Some(false)
        } else if offset >= size - threshold {
            Some(true)
        } else {
            None
        }
    };
    let at_right = edge(x - left, width)?;
    let at_bottom = edge(y - top, height)?;
    let (cx, dx) = if at_right { (right, 1) } else { (left, -1) };
    let (cy, dy) = if at_bottom { (bottom, 1) } else { (top, -1) };
    if outputs().any(|region| {
        contains(region, cx + dx, cy)
            || contains(region, cx, cy + dy)
            || contains(region, cx + dx, cy + dy)
    }) {
        return None;
    }
    Some(Corner {
        output,
        right: at_right,
        bottom: at_bottom,
    })
}
