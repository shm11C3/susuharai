//! Desktop notifications through the tools each OS already has: a
//! PowerShell toast on Windows, `osascript` on macOS and `notify-send` on
//! Linux. No extra library or background service is needed.

use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// PowerShell's registered app id, so the toast shows without registering
/// one for susuharai.
const POWERSHELL_APP_ID: &str =
    r"{1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}\WindowsPowerShell\v1.0\powershell.exe";

/// The program and arguments that show a notification on this OS.
pub(crate) fn command(title: &str, body: &str) -> (&'static str, Vec<String>) {
    if cfg!(windows) {
        (
            "powershell.exe",
            vec![
                "-NoProfile".into(),
                "-NonInteractive".into(),
                "-WindowStyle".into(),
                "Hidden".into(),
                "-EncodedCommand".into(),
                encode_powershell(&toast_script(title, body)),
            ],
        )
    } else if cfg!(target_os = "macos") {
        (
            "osascript",
            vec![
                "-e".into(),
                format!(
                    "display notification {} with title {}",
                    applescript_string(body),
                    applescript_string(title)
                ),
            ],
        )
    } else {
        ("notify-send", vec![title.into(), body.into()])
    }
}

/// Shows a notification.
///
/// # Errors
///
/// Fails if the notification tool is missing or reports an error.
pub(crate) fn send(title: &str, body: &str) -> Result<()> {
    let (program, args) = command(title, body);
    let status = Command::new(program)
        .args(&args)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("cannot run {program} to show a notification"))?;
    if !status.success() {
        bail!("{program} could not show the notification");
    }
    Ok(())
}

fn toast_script(title: &str, body: &str) -> String {
    format!(
        "$m = [Windows.UI.Notifications.ToastNotificationManager, Windows.UI.Notifications, ContentType = WindowsRuntime]\n\
         $xml = $m::GetTemplateContent([Windows.UI.Notifications.ToastTemplateType]::ToastText02)\n\
         $t = $xml.GetElementsByTagName('text')\n\
         $null = $t.Item(0).AppendChild($xml.CreateTextNode({}))\n\
         $null = $t.Item(1).AppendChild($xml.CreateTextNode({}))\n\
         $m::CreateToastNotifier({}).Show([Windows.UI.Notifications.ToastNotification]::new($xml))\n",
        powershell_string(title),
        powershell_string(body),
        powershell_string(POWERSHELL_APP_ID)
    )
}

/// A single-quoted PowerShell string; quotes inside are doubled.
fn powershell_string(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn applescript_string(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

/// `-EncodedCommand` takes base64 of the script in UTF-16LE, which avoids
/// quoting it for the command line.
fn encode_powershell(script: &str) -> String {
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64(&bytes)
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = u32::from_be_bytes([0, b[0], b[1], b[2]]);
        for i in 0..4 {
            if i <= chunk.len() {
                let index = usize::try_from((n >> (18 - 6 * i)) & 63).unwrap_or(0);
                out.push(char::from(ALPHABET[index]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_the_rfc_4648_vectors() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ];
        for (input, expected) in cases {
            assert_eq!(base64(input.as_bytes()), expected, "{input}");
        }
    }

    #[test]
    fn strings_are_quoted_for_each_shell() {
        assert_eq!(powershell_string("it's"), "'it''s'");
        assert_eq!(
            applescript_string(r#"say "hi" \o/"#),
            r#""say \"hi\" \\o/""#
        );
    }

    #[test]
    fn toast_script_carries_the_title_and_body() {
        let script = toast_script("susuharai", "Only 5 GiB free");
        assert!(script.contains("CreateTextNode('susuharai')"), "{script}");
        assert!(
            script.contains("CreateTextNode('Only 5 GiB free')"),
            "{script}"
        );
    }

    #[test]
    fn powershell_commands_are_utf16_base64() {
        assert_eq!(encode_powershell("ab"), "YQBiAA==");
    }
}
