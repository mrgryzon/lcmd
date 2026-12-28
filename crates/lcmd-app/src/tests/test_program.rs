//! Small programs for the user command tests: a `sh` one-liner, or on Windows
//! a script for Windows PowerShell (there is no `sh` there).

use std::path::Path;

/// A program and its first arguments that run `sh` (on Windows the script
/// `powershell`, saved in `directory` as `NAME.ps1`); further arguments are
/// `"$1"`… (`$args[0]`…).
pub fn script(directory: &Path, name: &str, sh: &str, powershell: &str) -> (String, Vec<String>) {
    if cfg!(windows) {
        let file = directory.join(format!("{name}.ps1"));
        std::fs::write(&file, powershell).unwrap();
        let arguments = [
            "-NoProfile",
            "-NonInteractive",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            file.to_str().unwrap(),
        ];
        (
            "powershell".to_owned(),
            arguments.map(str::to_owned).to_vec(),
        )
    } else {
        (
            "sh".to_owned(),
            vec!["-c".to_owned(), sh.to_owned(), "sh".to_owned()],
        )
    }
}

/// [`script`] that writes its arguments, one per line, to `file` in the folder
/// it runs in. The file appears complete: tests wait for it.
pub fn write_arguments(directory: &Path, file: &str) -> (String, Vec<String>) {
    script(
        directory,
        &format!("write-{file}"),
        &format!(
            "for a in \"$@\"; do printf '%s\\n' \"$a\"; done > .{file}.part; mv .{file}.part {file}"
        ),
        &format!(
            "$text = ($args | ForEach-Object {{ \"$_`n\" }}) -join ''\n\
             [IO.File]::WriteAllText((Join-Path (Get-Location).ProviderPath '{file}'), $text)\n"
        ),
    )
}
