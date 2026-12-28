//! Runs a CLI tool without blocking the UI, with a bounded timeout.

use std::path::Path;
use std::time::Duration;

use tokio::process::Command;

use super::{binary, AppError};

pub struct ProcessResult {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub exit_code: i32,
}

pub async fn run(
    executable: &Path,
    arguments: &[String],
    timeout: Duration,
) -> Result<ProcessResult, AppError> {
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("PATH", binary::augmented_path())
        .kill_on_drop(true)
        .creation_flags_hide();

    let child = command.spawn().map_err(|error| {
        AppError::new(format!(
            "Не удалось запустить {}: {error}",
            executable.display()
        ))
    })?;

    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Ok(Ok(output)) => Ok(ProcessResult {
            stdout: output.stdout,
            stderr: output.stderr,
            exit_code: output.status.code().unwrap_or(-1),
        }),
        Ok(Err(error)) => Err(AppError::new(format!(
            "{} завершился с ошибкой: {error}",
            executable.display()
        ))),
        Err(_) => Err(AppError::new("Превышено время ожидания")),
    }
}

trait HideWindow {
    fn creation_flags_hide(&mut self) -> &mut Self;
}

impl HideWindow for Command {
    fn creation_flags_hide(&mut self) -> &mut Self {
        #[cfg(windows)]
        {
            self.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
        self
    }
}
