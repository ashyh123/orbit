//! The Help menu: telling us about a problem, and the pages on the website
//! that may already answer it.
//!
//! Send Feedback… works as a crash report does (see `crash_report`): it opens
//! a new mail to us with the app's log attached, and nothing goes until the
//! person sends it. The mail's first line says the log is there and what is
//! in it, so they can take it out.

use std::{fs, path::PathBuf};

use gpui::App;

use crate::{
    actions::{SendFeedback, ShowKnownIssues, ShowPrivacyPolicy, ShowWebsite},
    brand, crash_report, logging,
};

/// How much of the log goes with a mail: the end of it, which is where the
/// problem most likely is. Mail shows a big log slowly.
const SENT_LOG_CAP: usize = 1024 * 1024;

pub fn init(cx: &mut App) {
    cx.on_action(|_: &SendFeedback, cx| send_feedback(cx));
    cx.on_action(|_: &ShowKnownIssues, cx| open(known_issues_url(), cx));
    cx.on_action(|_: &ShowWebsite, cx| open(brand::WEBSITE_URL.to_string(), cx));
    cx.on_action(|_: &ShowPrivacyPolicy, cx| open(privacy_url(), cx));
}

fn open(url: String, cx: &mut App) {
    crate::browser::open_urls(vec![url], cx);
}

fn known_issues_url() -> String {
    format!("{}/issues", brand::WEBSITE_URL)
}

fn privacy_url() -> String {
    format!("{}/blob/main/README.md", brand::WEBSITE_URL)
}

/// What the mail says about the log.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Log {
    Attached,
    /// Shown in the Finder, for attaching by hand where Mail could not.
    Shown,
    Missing,
}

const SENT_LOG_NAME: &str = concat!(brand::name!(), " log.log");

fn subject() -> String {
    crate::i18n::tf(
        || format!("{} {} 反馈", brand::SHORT_NAME, env!("CARGO_PKG_VERSION")),
        || {
            format!(
                "{} {} feedback",
                brand::SHORT_NAME,
                env!("CARGO_PKG_VERSION")
            )
        },
    )
}

fn body(system: &str, log: Log) -> String {
    let what = crate::i18n::t(
        concat!(
            brand::short_name!(),
            " 近期运行情况（窗口、扩展、下载启动、错误等）以及所用版本和 Mac 机型信息，其中不包含您访问过的网页名称。"
        ),
        concat!(
            "what ",
            brand::short_name!(),
            " did lately (windows, extensions, downloads starting, errors) and which version \
             ran on which Mac. It does not name the pages you visited."
        ),
    );
    let first = match log {
        Log::Attached => crate::i18n::tf(
            || {
                format!("已附上 {} 的日志（{SENT_LOG_NAME}）：包含 {what} 如不想发送，可从邮件中移除该附件。", brand::SHORT_NAME)
            },
            || {
                format!(
                "{}'s log is attached ({SENT_LOG_NAME}): {what} Remove it from this mail if you \
                 would rather not send it.",
                brand::SHORT_NAME
            )
            },
        ),
        Log::Shown => crate::i18n::tf(
            || {
                format!("已在访达中显示 {} 的日志（{SENT_LOG_NAME}），您可根据需要手动添加附件：包含 {what}", brand::SHORT_NAME)
            },
            || {
                format!(
                    "{}'s log is shown in the Finder ({SENT_LOG_NAME}), for you to attach if you \
                 like: {what}",
                    brand::SHORT_NAME
                )
            },
        ),
        Log::Missing => {
            crate::i18n::t("没有可附带的日志。", "There was no log to include.").to_string()
        }
    };
    let prompt = crate::i18n::t(
        "发生了什么问题？您原本期望它如何表现？",
        "What happened, and what did you expect to happen?",
    );
    format!(
        "{first}\n\n{prompt}\n\n\n\n\
         ---\n{} {}\n{system}\n",
        brand::SHORT_NAME,
        env!("CARGO_PKG_VERSION"),
    )
}

/// The end of the log, the earlier file first, with the home folder's path
/// written as `~` so the mail does not carry the account's name.
fn log_to_send(previous: &str, current: &str, home: Option<&str>, cap: usize) -> String {
    let mut text = format!("{previous}{current}");
    if text.len() > cap {
        let mut start = text.len() - cap;
        while !text.is_char_boundary(start) {
            start += 1;
        }
        // From the start of a line.
        if let Some(newline) = text[start..].find('\n') {
            start += newline + 1;
        }
        text.drain(..start);
    }
    match home.filter(|home| home.len() > 1) {
        Some(home) => text.replace(&format!("{}/", home.trim_end_matches('/')), "~/"),
        None => text,
    }
}

/// Writes the log to send beside the log, and says where.
fn write_log_to_send() -> Option<PathBuf> {
    let read = |path: Option<PathBuf>| {
        path.and_then(|path| fs::read(path).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .unwrap_or_default()
    };
    let current = read(logging::current_file());
    let previous = read(logging::previous_file());
    if current.is_empty() && previous.is_empty() {
        return None;
    }
    let home = std::env::var("HOME").ok();
    let text = log_to_send(&previous, &current, home.as_deref(), SENT_LOG_CAP);
    let path = brand::logs_dir()?.join(SENT_LOG_NAME);
    match fs::write(&path, text) {
        Ok(()) => Some(path),
        Err(error) => {
            log::warn!("could not write the log to send: {error}");
            None
        }
    }
}

/// Starts a mail to us with the log attached. Without Mail set up, a
/// `mailto:` link opens whatever handles mail and the log is shown in the
/// Finder.
fn send_feedback(cx: &mut App) {
    let log = write_log_to_send();
    if crash_report::ADDRESS.is_empty() {
        cx.open_url(&known_issues_url());
        if let Some(log) = log.as_deref() {
            cx.reveal_path(log);
        }
        return;
    }
    let system = logging::system();
    let attached = if log.is_some() {
        Log::Attached
    } else {
        Log::Missing
    };
    if crash_report::compose_in_mail(&subject(), &body(&system, attached), log.as_deref()) {
        return;
    }
    log::info!("no mail compose service, falling back to mailto");
    let shown = if log.is_some() {
        Log::Shown
    } else {
        Log::Missing
    };
    cx.open_url(&crash_report::mailto(
        crash_report::ADDRESS,
        &subject(),
        &body(&system, shown),
    ));
    if let Some(log) = log.as_deref() {
        cx.reveal_path(log);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_mail_says_first_that_the_log_is_there_and_what_is_in_it() {
        crate::i18n::with_language(crate::i18n::UiLanguage::En, || {
            let attached = body("macOS 15.1, arm64, Apple M2", Log::Attached);
            let first = attached.lines().next().unwrap();
            assert!(first.contains("log is attached"), "{first}");
            assert!(first.contains("Remove it"), "{first}");
            assert!(first.contains("does not name the pages"), "{first}");
            assert!(attached.contains(env!("CARGO_PKG_VERSION")));
            assert!(attached.contains("macOS 15.1, arm64, Apple M2"));
            let shown = body("macOS", Log::Shown);
            assert!(shown.lines().next().unwrap().contains("Finder"));
            assert!(body("macOS", Log::Missing).starts_with("There was no log"));
        });
    }

    #[test]
    fn the_end_of_the_log_is_sent_from_the_start_of_a_line() {
        let sent = log_to_send("old one\nold two\n", "new one\nnew two\n", None, 20);
        assert_eq!(sent, "new one\nnew two\n");
        let all = log_to_send("old\n", "new\n", None, 100);
        assert_eq!(all, "old\nnew\n");
    }

    #[test]
    fn the_end_of_the_log_never_splits_a_letter() {
        let sent = log_to_send("", "ååå\nend\n", None, 6);
        assert_eq!(sent, "end\n");
    }

    #[test]
    fn the_home_folder_is_not_named_in_what_is_sent() {
        let sent = log_to_send(
            "",
            "moved /Users/emil/Library/Logs/Bark Browser\n/Users/emilia/x\n",
            Some("/Users/emil"),
            1000,
        );
        assert_eq!(sent, "moved ~/Library/Logs/Bark Browser\n/Users/emilia/x\n");
    }

    #[test]
    fn the_help_pages_are_on_the_website() {
        assert!(known_issues_url().starts_with(brand::WEBSITE_URL));
        assert!(known_issues_url().ends_with("/issues"));
        assert_eq!(
            privacy_url(),
            format!("{}/blob/main/README.md", brand::WEBSITE_URL)
        );
    }
}
