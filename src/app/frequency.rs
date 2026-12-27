//! The editor belongs to one live settings page. Changes are stored only
//! after an explicit save and never implicitly register system tasks.
use super::{Level, Source};
use crate::config::{Config, Frequency};
use std::sync::mpsc;

#[derive(Clone, PartialEq)]
pub struct FrequencyForm {
    pub values: [String; 3],
    pub saving: bool,
    pub error: Option<String>,
    pub protected: bool,
    original: Frequency,
}

impl FrequencyForm {
    pub(super) fn new(cfg: &Config, protected: bool) -> Self {
        Self {
            values: [cfg.normal_minutes, cfg.watch_minutes, cfg.retry_minutes]
                .map(|n| n.to_string()),
            saving: false,
            error: None,
            protected,
            original: Frequency::from(cfg),
        }
    }

    pub fn defaults() -> [String; 3] {
        Self::new(&Config::default(), false).values
    }

    pub fn parse(values: &[String; 3]) -> Result<Frequency, String> {
        let minutes = |s: &str, name: &str| {
            s.trim()
                .parse::<i64>()
                .map_err(|_| format!("{name}请填写整数分钟"))
        };
        let frequency = Frequency {
            normal_minutes: minutes(&values[0], "常规检查")?,
            watch_minutes: minutes(&values[1], "观察期")?,
            retry_minutes: minutes(&values[2], "失败重试")?,
        };
        frequency.validate().map_err(|e| e.to_string())?;
        Ok(frequency)
    }

    pub fn hint(&self, values: &[String; 3]) -> (Level, String) {
        let frequency = match Self::parse(values) {
            Ok(f) => f,
            Err(message) => return (Level::Error, message),
        };
        if frequency == self.original {
            return (
                Level::Neutral,
                "每项可填 1 至 10080 分钟，观察期间隔不能超过常规间隔。".into(),
            );
        }
        let wake = frequency.wake_minutes();
        if self.original.wake_minutes() == wake {
            (
                Level::Neutral,
                format!("按配置每 {wake} 分钟唤起一次 CLI。请确认系统计划与此一致。"),
            )
        } else {
            (
                Level::Warning,
                format!(
                    "需要每 {wake} 分钟唤起一次 CLI。若已启用自动检查，保存后请点击“安装计划”更新触发器。"
                ),
            )
        }
    }
}

#[derive(Default)]
pub(super) struct Edit {
    pub form: Option<FrequencyForm>,
    writer: Option<mpsc::Receiver<Result<Frequency, String>>>,
    pub saved: Option<(Level, String)>,
}

impl Edit {
    pub fn saving(&self) -> bool {
        self.writer.is_some()
    }

    pub fn save(&mut self, source: &Source, values: [String; 3]) {
        if source.offline || self.saving() {
            return;
        }
        let Some(form) = &mut self.form else { return };
        form.values = values;
        let new = match FrequencyForm::parse(&form.values) {
            Ok(new) => new,
            Err(e) => {
                form.error = Some(e);
                return;
            }
        };
        let expected = form.original;
        if expected == new {
            self.form = None;
            return;
        }
        form.error = None;
        form.saving = true;
        let source = source.clone();
        let (tx, rx) = mpsc::channel();
        self.writer = Some(rx);
        std::thread::spawn(move || {
            let result = super::actions::save_frequency(&source, expected, new)
                .map(|_| new)
                .map_err(|e| format!("{e:#}"));
            let _ = tx.send(result);
        });
    }

    pub fn poll(&mut self) -> bool {
        let Some(rx) = &self.writer else { return false };
        let result = match rx.try_recv() {
            Ok(r) => r,
            Err(mpsc::TryRecvError::Empty) => return false,
            Err(mpsc::TryRecvError::Disconnected) => Err("保存中断，请刷新检查设置".into()),
        };
        self.writer = None;
        let Some(mut form) = self.form.take() else {
            return false;
        };
        match result {
            Ok(new) => {
                let wake = new.wake_minutes();
                self.saved = Some(if wake != form.original.wake_minutes() {
                    (
                        Level::Warning,
                        format!(
                            "频率已保存。若已启用自动检查，请点“安装计划”将系统唤起间隔更新为 {wake} 分钟。"
                        ),
                    )
                } else {
                    (Level::Good, "检查频率已保存。".into())
                });
            }
            Err(e) => {
                form.error = Some(e);
                form.saving = false;
                self.form = Some(form);
            }
        }
        true
    }
}
