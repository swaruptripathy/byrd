//! Native zero-login macOS app connectors (Calendar, Reminders, Mail, Notes).
//! Uses macOS `osascript` with `on run argv` (never string-interpolating user input)
//! so Byrd works out-of-the-box with every account already signed into macOS
//! (iCloud, Gmail, Google Calendar, Exchange) with zero OAuth JSON or API keys.

use anyhow::{anyhow, Context, Result};
use std::time::Duration;

#[cfg(target_os = "macos")]
async fn run_applescript(script: &str, args: &[&str]) -> Result<String> {
    let mut cmd = tokio::process::Command::new("osascript");
    cmd.arg("-e").arg(script);
    for a in args {
        cmd.arg(a);
    }
    let out = tokio::time::timeout(Duration::from_secs(12), cmd.output())
        .await
        .map_err(|_| {
            anyhow!(
                "macOS app timed out — check your Mac screen for an Automation permission popup"
            )
        })?
        .context("failed to run osascript")?;

    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(anyhow!(
            "macOS app error: {}",
            if stderr.is_empty() {
                "permission denied or app unavailable".to_string()
            } else {
                stderr
            }
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(not(target_os = "macos"))]
async fn run_applescript(_script: &str, _args: &[&str]) -> Result<String> {
    Err(anyhow!("Native Apple app connectors require macOS"))
}

pub fn is_supported() -> bool {
    cfg!(target_os = "macos")
}

pub async fn calendar_list_events(days_ahead: i64) -> Result<String> {
    let days = days_ahead.clamp(1, 14).to_string();
    let script = r#"
on run argv
    set daysAhead to (item 1 of argv) as integer
    set startD to (current date)
    set hours of startD to 0
    set minutes of startD to 0
    set seconds of startD to 0
    set endD to startD + (daysAhead * days)
    set outList to {}
    tell application "Calendar"
        repeat with cal in calendars
            try
                set evs to (every event of cal whose start date ≥ startD and start date ≤ endD)
                repeat with ev in evs
                    if (count of outList) ≥ 15 then exit repeat
                    set s to summary of ev
                    set st to short date string of (start date of ev) & " " & time string of (start date of ev)
                    set end of outList to (st & " — " & s & " [" & (name of cal) & "]")
                end repeat
            end try
            if (count of outList) ≥ 15 then exit repeat
        end repeat
    end tell
    if (count of outList) is 0 then
        return "No upcoming calendar events in the next " & daysAhead & " day(s)."
    end if
    set AppleScript's text item delimiters to linefeed
    return outList as text
end run
"#;
    run_applescript(script, &[&days]).await
}

pub async fn calendar_create_event(
    title: &str,
    start_datetime: &str,
    duration_minutes: i64,
) -> Result<String> {
    let dur = duration_minutes.clamp(5, 480).to_string();
    let script = r#"
on run argv
    set evTitle to item 1 of argv
    set startStr to item 2 of argv
    set durMins to (item 3 of argv) as integer
    set startD to date startStr
    set endD to startD + (durMins * minutes)
    tell application "Calendar"
        set targetCal to first calendar whose writable is true
        tell targetCal
            make new event at end with properties {summary:evTitle, start date:startD, end date:endD}
        end tell
        return "Created event '" & evTitle & "' on calendar '" & (name of targetCal) & "' at " & (startD as string)
    end tell
end run
"#;
    run_applescript(script, &[title, start_datetime, &dur]).await
}

pub async fn reminders_list() -> Result<String> {
    let script = r#"
on run argv
    set outList to {}
    tell application "Reminders"
        set itemsList to (reminders whose completed is false)
        set maxCount to 15
        if (count of itemsList) < maxCount then set maxCount to (count of itemsList)
        repeat with i from 1 to maxCount
            set r to item i of itemsList
            set nm to name of r
            try
                set dd to due date of r
                set end of outList to ("• " & nm & " (due " & (short date string of dd) & ")")
            on error
                set end of outList to ("• " & nm)
            end try
        end repeat
    end tell
    if (count of outList) is 0 then
        return "No open reminders."
    end if
    set AppleScript's text item delimiters to linefeed
    return outList as text
end run
"#;
    run_applescript(script, &[]).await
}

pub async fn reminders_add(title: &str, notes: &str) -> Result<String> {
    let script = r#"
on run argv
    set rTitle to item 1 of argv
    set rBody to item 2 of argv
    tell application "Reminders"
        tell default list
            make new reminder with properties {name:rTitle, body:rBody}
        end tell
    end tell
    return "Added reminder: " & rTitle
end run
"#;
    run_applescript(script, &[title, notes]).await
}

pub async fn mail_list_recent(limit: i64, unread_only: bool) -> Result<String> {
    let lim = limit.clamp(1, 12).to_string();
    let unread_flag = if unread_only { "1" } else { "0" };
    let script = r#"
on run argv
    set lim to (item 1 of argv) as integer
    set unreadOnly to (item 2 of argv) is "1"
    set outList to {}
    tell application "Mail"
        if unreadOnly then
            set msgs to (messages of inbox whose read status is false)
        else
            set msgs to messages of inbox
        end if
        set total to count of msgs
        if total > lim then set total to lim
        repeat with i from 1 to total
            set m to item i of msgs
            set subj to subject of m
            set snd to sender of m
            set rd to read status of m
            set tag to ""
            if not rd then set tag to "[UNREAD] "
            set end of outList to (tag & subj & " — from " & snd)
        end repeat
    end tell
    if (count of outList) is 0 then
        if unreadOnly then
            return "No unread emails in your inbox."
        else
            return "Your inbox is empty."
        end if
    end if
    set AppleScript's text item delimiters to linefeed
    return outList as text
end run
"#;
    run_applescript(script, &[&lim, unread_flag]).await
}

pub async fn mail_search(query: &str) -> Result<String> {
    let script = r#"
on run argv
    set q to item 1 of argv
    set outList to {}
    tell application "Mail"
        set msgs to (messages of inbox whose subject contains q or sender contains q)
        set total to count of msgs
        if total > 10 then set total to 10
        repeat with i from 1 to total
            set m to item i of msgs
            set end of outList to ((subject of m) & " — from " & (sender of m) & " (" & (short date string of (date received of m)) & ")")
        end repeat
    end tell
    if (count of outList) is 0 then
        return "No inbox emails matched '" & q & "'."
    end if
    set AppleScript's text item delimiters to linefeed
    return outList as text
end run
"#;
    run_applescript(script, &[query]).await
}

pub async fn mail_send(to: &str, subject: &str, body: &str) -> Result<String> {
    let script = r#"
on run argv
    set toAddr to item 1 of argv
    set subj to item 2 of argv
    set bodyTxt to item 3 of argv
    tell application "Mail"
        set msg to make new outgoing message with properties {subject:subj, content:bodyTxt, visible:false}
        tell msg
            make new to recipient at end of to recipients with properties {address:toAddr}
        end tell
        send msg
    end tell
    return "Sent email '" & subj & "' to " & toAddr
end run
"#;
    run_applescript(script, &[to, subject, body]).await
}

pub async fn notes_search(query: &str) -> Result<String> {
    let script = r#"
on run argv
    set q to item 1 of argv
    set outList to {}
    tell application "Notes"
        if q is "" then
            set ns to notes
        else
            set ns to (notes whose name contains q or plaintext contains q)
        end if
        set total to count of ns
        if total > 8 then set total to 8
        repeat with i from 1 to total
            set n to item i of ns
            set preview to plaintext of n
            if (length of preview) > 140 then set preview to text 1 thru 140 of preview
            set end of outList to ((name of n) & ": " & preview)
        end repeat
    end tell
    if (count of outList) is 0 then
        return "No matching Apple Notes found."
    end if
    set AppleScript's text item delimiters to linefeed
    return outList as text
end run
"#;
    run_applescript(script, &[query]).await
}

pub async fn notes_create(title: &str, body: &str) -> Result<String> {
    let script = r#"
on run argv
    set nTitle to item 1 of argv
    set nBody to item 2 of argv
    tell application "Notes"
        make new note with properties {name:nTitle, body:"<h1>" & nTitle & "</h1><p>" & nBody & "</p>"}
    end tell
    return "Saved Apple Note: " & nTitle
end run
"#;
    run_applescript(script, &[title, body]).await
}
