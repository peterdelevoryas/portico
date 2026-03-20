use std::env;
use std::future::Future;
use std::io::{self, IsTerminal, Write};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread;
use std::time::Duration;

use anyhow::Result;

const DEFAULT_SPINNER_STYLE: SpinnerStyle = SpinnerStyle::Arc;

const SPINNER_FRAMES_CIRCLE: &[&str] = &["◐", "◓", "◑", "◒"];
const SPINNER_FRAMES_ARC: &[&str] = &["◜", "◠", "◝", "◞", "◡", "◟"];
const SPINNER_FRAMES_PIPE: &[&str] = &["┤", "┘", "┴", "└", "├", "┌", "┬", "┐"];
const SPINNER_FRAMES_BRAILLE: &[&str] = &["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Clone, Copy)]
pub enum StepStyle {
    Spinner,
    Interactive,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SpinnerStyle {
    Circle,
    Arc,
    Pipe,
    Braille,
}

impl SpinnerStyle {
    fn from_env() -> Self {
        env::var("PORTICO_SPINNER_STYLE")
            .ok()
            .as_deref()
            .and_then(parse_spinner_style)
            .unwrap_or(DEFAULT_SPINNER_STYLE)
    }

    fn frames(self) -> &'static [&'static str] {
        match self {
            SpinnerStyle::Circle => SPINNER_FRAMES_CIRCLE,
            SpinnerStyle::Arc => SPINNER_FRAMES_ARC,
            SpinnerStyle::Pipe => SPINNER_FRAMES_PIPE,
            SpinnerStyle::Braille => SPINNER_FRAMES_BRAILLE,
        }
    }
}

pub struct ProgressReporter {
    enabled: bool,
    total_steps: usize,
    next_step: usize,
    spinner_style: SpinnerStyle,
}

impl ProgressReporter {
    pub fn new(total_steps: usize) -> Self {
        Self {
            enabled: io::stderr().is_terminal(),
            total_steps,
            next_step: 0,
            spinner_style: SpinnerStyle::from_env(),
        }
    }

    pub fn run_step<T, F>(
        &mut self,
        message: impl Into<String>,
        style: StepStyle,
        f: F,
    ) -> Result<T>
    where
        F: FnOnce() -> Result<T>,
    {
        self.next_step += 1;
        let step = ProgressStep::start(
            self.enabled,
            self.next_step,
            self.total_steps,
            self.spinner_style,
            message.into(),
            style,
        );
        let result = f();
        match result {
            Ok(value) => {
                step.finish_ok();
                Ok(value)
            }
            Err(err) => {
                step.finish_err();
                Err(err)
            }
        }
    }

    pub async fn run_async_step<T, Fut>(
        &mut self,
        message: impl Into<String>,
        style: StepStyle,
        fut: Fut,
    ) -> Result<T>
    where
        Fut: Future<Output = Result<T>>,
    {
        self.next_step += 1;
        let step = ProgressStep::start(
            self.enabled,
            self.next_step,
            self.total_steps,
            self.spinner_style,
            message.into(),
            style,
        );
        let result = fut.await;
        match result {
            Ok(value) => {
                step.finish_ok();
                Ok(value)
            }
            Err(err) => {
                step.finish_err();
                Err(err)
            }
        }
    }
}

struct ProgressStep {
    enabled: bool,
    index: usize,
    total_steps: usize,
    message: String,
    style: StepStyle,
    spinner_stop: Option<Arc<AtomicBool>>,
    spinner_thread: Option<thread::JoinHandle<()>>,
}

impl ProgressStep {
    fn start(
        enabled: bool,
        index: usize,
        total_steps: usize,
        spinner_style: SpinnerStyle,
        message: String,
        style: StepStyle,
    ) -> Self {
        match (enabled, style) {
            (true, StepStyle::Spinner) => {
                let stop = Arc::new(AtomicBool::new(false));
                let stop_signal = Arc::clone(&stop);
                let spinner_message = message.clone();
                let frames = spinner_style.frames();
                let handle = thread::spawn(move || {
                    let mut frame_idx = 0usize;
                    while !stop_signal.load(Ordering::Relaxed) {
                        let _ = render_tty_line(
                            frames[frame_idx % frames.len()],
                            index,
                            total_steps,
                            &spinner_message,
                            active_progress_ratio(index, total_steps, frame_idx),
                            false,
                        );
                        thread::sleep(Duration::from_millis(80));
                        frame_idx += 1;
                    }
                });
                Self {
                    enabled,
                    index,
                    total_steps,
                    message,
                    style,
                    spinner_stop: Some(stop),
                    spinner_thread: Some(handle),
                }
            }
            (true, StepStyle::Interactive) => {
                let _ = clear_line();
                let _ = print_checkpoint_line(index, total_steps, &message);
                Self {
                    enabled,
                    index,
                    total_steps,
                    message,
                    style,
                    spinner_stop: None,
                    spinner_thread: None,
                }
            }
            (false, _) => {
                let _ = print_line("[..]", index, total_steps, &message);
                Self {
                    enabled,
                    index,
                    total_steps,
                    message,
                    style,
                    spinner_stop: None,
                    spinner_thread: None,
                }
            }
        }
    }

    fn finish_ok(mut self) {
        self.finish("[ok]");
    }

    fn finish_err(mut self) {
        self.finish("[err]");
    }

    fn finish(&mut self, status: &str) {
        if !self.enabled {
            let _ = print_line(status, self.index, self.total_steps, &self.message);
            return;
        }

        if let Some(stop) = &self.spinner_stop {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(handle) = self.spinner_thread.take() {
            let _ = handle.join();
        }

        let is_final = self.index == self.total_steps;
        let ok = status == "[ok]";
        let symbol = if ok { "✓" } else { "✕" };

        match self.style {
            StepStyle::Spinner => {
                if ok && !is_final {
                    let _ = clear_line();
                } else {
                    let _ = render_tty_line(
                        symbol,
                        self.index,
                        self.total_steps,
                        &self.message,
                        completed_progress_ratio(self.index, self.total_steps),
                        true,
                    );
                }
            }
            StepStyle::Interactive => {
                if !ok {
                    let _ = print_line("✕", self.index, self.total_steps, &self.message);
                }
            }
        }
    }
}

fn render_tty_line(
    symbol: &str,
    index: usize,
    total_steps: usize,
    message: &str,
    ratio: f32,
    newline: bool,
) -> io::Result<()> {
    let width = terminal_width();
    let content = fit_to_width(
        &format!(" {symbol} [{index}/{total_steps}] {message}"),
        width,
    );
    let chars: Vec<char> = content.chars().collect();
    let fill = ((width as f32) * ratio.clamp(0.0, 1.0)).round() as usize;
    let fill = fill.min(width);
    let filled: String = chars.iter().take(fill).collect();
    let remaining: String = chars.iter().skip(fill).collect();

    let mut stderr = io::stderr().lock();
    write!(
        stderr,
        "\r\x1b[38;2;255;255;255m\x1b[48;2;22;120;104m{filled}\x1b[38;2;214;222;235m\x1b[48;2;34;40;49m{remaining}\x1b[0m"
    )?;
    if newline {
        writeln!(stderr)?;
    }
    stderr.flush()
}

fn print_line(status: &str, index: usize, total_steps: usize, message: &str) -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    writeln!(stderr, "{status} [{index}/{total_steps}] {message}")?;
    stderr.flush()
}

fn print_checkpoint_line(index: usize, total_steps: usize, message: &str) -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    writeln!(
        stderr,
        "\x1b[38;2;150;161;175m↳ [{index}/{total_steps}]\x1b[0m {message}"
    )?;
    stderr.flush()
}

fn clear_line() -> io::Result<()> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "\r\x1b[2K")?;
    stderr.flush()
}

fn completed_progress_ratio(index: usize, total_steps: usize) -> f32 {
    let total = total_steps.max(1) as f32;
    index as f32 / total
}

fn active_progress_ratio(index: usize, total_steps: usize, frame_idx: usize) -> f32 {
    let total = total_steps.max(1) as f32;
    let step_start = index.saturating_sub(1) as f32;
    let phase = 1.0 - (-(frame_idx as f32 + 1.0) / 18.0).exp();
    (step_start + 0.14 + (phase * 0.72)) / total
}

fn parse_spinner_style(value: &str) -> Option<SpinnerStyle> {
    let normalized = value.trim().to_ascii_lowercase();
    match normalized.as_str() {
        "circle" | "circles" => Some(SpinnerStyle::Circle),
        "arc" | "sweep" => Some(SpinnerStyle::Arc),
        "pipe" | "pipes" => Some(SpinnerStyle::Pipe),
        "braille" => Some(SpinnerStyle::Braille),
        _ => None,
    }
}

fn terminal_width() -> usize {
    env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|width| *width >= 20)
        .unwrap_or(80)
}

fn fit_to_width(value: &str, width: usize) -> String {
    let mut chars: Vec<char> = value.chars().collect();
    if chars.len() > width {
        let truncate_to = width.saturating_sub(1);
        chars.truncate(truncate_to);
        if width > 0 {
            chars.push('…');
        }
    }
    while chars.len() < width {
        chars.push(' ');
    }
    chars.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::{SpinnerStyle, parse_spinner_style};

    #[test]
    fn parse_spinner_style_accepts_named_variants() {
        assert_eq!(parse_spinner_style("circle"), Some(SpinnerStyle::Circle));
        assert_eq!(parse_spinner_style("arc"), Some(SpinnerStyle::Arc));
        assert_eq!(parse_spinner_style("pipe"), Some(SpinnerStyle::Pipe));
        assert_eq!(parse_spinner_style("braille"), Some(SpinnerStyle::Braille));
    }

    #[test]
    fn parse_spinner_style_rejects_unknown_values() {
        assert_eq!(parse_spinner_style("quarter"), None);
        assert_eq!(parse_spinner_style(""), None);
    }
}
