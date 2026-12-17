use super::{
    Driver,
    driver::{LIMIT, Snapshot},
    remaining,
};
use crate::{Error, Result};
use serde_json::{Value, json};
use std::{
    thread,
    time::{Duration, Instant},
};

const CHAT: &str = "AXTextArea|chat-input-mode|tab_stop_model_selector|send_button";
const MENU: &str = "AXTextArea|chat-input-mode|tab_stop_model_selector|send_button|Carbon|Neon|代码和复杂工作|更深入的分析";
const MODE: &str = "chat-input-mode-assign";
const NO_MODE: Error = Error(5, "TASK_MODE_UNAVAILABLE");
const NO_TARGET: Error = Error(5, "AX_TARGET_UNAVAILABLE");
const UNCONFIRMED: Error = Error(5, "SEND_NOT_CONFIRMED");

struct Ui<'a> {
    driver: &'a Driver,
    win: &'a Value,
    deadline: Instant,
    retry: Duration,
}

fn model_error(target: &str) -> Error {
    if target.eq_ignore_ascii_case("Carbon") {
        Error(5, "MODEL_NOT_CARBON")
    } else {
        Error(5, "MODEL_NOT_NEON")
    }
}

fn word_hit(row: &str, word: &str) -> bool {
    row.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|token| token.eq_ignore_ascii_case(word))
}

fn word_pair_hit(row: &str, first: &str, second: &str) -> bool {
    let mut prev = None;
    for token in row
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|t| !t.is_empty())
    {
        if prev.is_some_and(|p: &str| p.eq_ignore_ascii_case(first))
            && token.eq_ignore_ascii_case(second)
        {
            return true;
        }
        prev = Some(token);
    }
    false
}

fn menu_hit(row: &str, target: &str) -> bool {
    if row.contains("sidebar.")
        || row.contains("tab_stop_model_selector")
        || !row.contains("AXButton")
    {
        return false;
    }
    let (model, zh) = if target.eq_ignore_ascii_case("Carbon") {
        ("Carbon", "代码和复杂工作")
    } else {
        ("Neon", "更深入的分析")
    };
    word_pair_hit(row, "4", model) || row.contains(zh)
}

fn unique_menu_item<'a>(view: &'a Snapshot, target: &str) -> Option<&'a str> {
    if !view.complete() {
        return None;
    }
    let candidates: Vec<&str> = view.rows().filter(|r| menu_hit(r, target)).collect();
    match candidates.as_slice() {
        [item] => Some(*item),
        _ => None,
    }
}

fn base_ready(chat: &Snapshot) -> Result<()> {
    if !chat.by_id(MODE).is_some_and(|s| s.contains("切换到对话")) {
        return Err(NO_MODE);
    }
    chat.by_role("AXTextArea").ok_or(NO_TARGET)?;
    if !chat.complete() {
        return Err(NO_TARGET);
    }
    Ok(())
}

fn ready(chat: &Snapshot, target: &str) -> Result<()> {
    base_ready(chat)?;
    if !chat
        .by_id("tab_stop_model_selector")
        .is_some_and(|s| word_hit(s, target))
    {
        return Err(model_error(target));
    }
    Ok(())
}

fn dirty(chat: &Snapshot) -> bool {
    chat.by_id("send_button").is_some() || chat.input_value().is_some_and(|s| !s.is_empty())
}

impl Ui<'_> {
    fn limit(&self) -> Result<Duration> {
        Ok(LIMIT.min(remaining(self.deadline)?))
    }

    fn read(&self, query: &str) -> Result<Snapshot> {
        self.driver.state(self.win, query, self.limit()?)
    }

    fn press(&self, token: String) -> Result<()> {
        self.driver.call(
            "click",
            json!({"session":self.win["session"],"element_token":token,"action":"press"}),
            self.limit()?,
        )?;
        Ok(())
    }

    fn clear(&self, chat: &Snapshot) -> Result<()> {
        let token = chat.token(chat.by_role("AXTextArea").ok_or(NO_TARGET)?)?;
        self.driver.call(
            "set_value",
            json!({"session":self.win["session"],"element_token":token,"value":""}),
            self.limit()?,
        )?;
        Ok(())
    }

    fn poll(
        &self,
        query: &str,
        start: Instant,
        last: Option<Error>,
        fallback: Error,
    ) -> Result<Snapshot> {
        if last.is_some() {
            let left = self
                .retry
                .saturating_sub(start.elapsed())
                .min(remaining(self.deadline)?);
            thread::sleep(left.min(Duration::from_millis(200)).min(self.retry / 5));
        }
        let total = self.limit()?;
        if start.elapsed() >= self.retry
            && let Some(error) = last
        {
            return Err(error);
        }
        // The retry window gates starting another walk. Once started, allow a
        // full AX walk, bounded by the task deadline, even near the window's end.
        let budget = if self.retry.is_zero() {
            total
        } else {
            total.min(self.retry)
        };
        match self.driver.state(self.win, query, budget) {
            Err(Error(4, _)) if budget < total => Err(last.unwrap_or(fallback)),
            result => result,
        }
    }

    fn wait(&self, query: &str, check: impl Fn(&Snapshot) -> Result<()>) -> Result<Snapshot> {
        let start = Instant::now();
        let mut last = None;
        loop {
            let view = self.poll(query, start, last, NO_TARGET)?;
            match check(&view) {
                Ok(()) => return Ok(view),
                Err(error) => last = Some(error),
            }
        }
    }

    fn ensure_model(&self, chat: Snapshot, target: &str) -> Result<Snapshot> {
        if chat
            .by_id("tab_stop_model_selector")
            .is_some_and(|s| word_hit(s, target))
        {
            return Ok(chat);
        }
        let missing = || model_error(target);
        let selector = chat.by_id("tab_stop_model_selector").ok_or_else(missing)?;
        self.press(chat.token(selector)?)?;
        let menu = self.wait(MENU, |view| {
            unique_menu_item(view, target)
                .ok_or_else(missing)
                .map(|_| ())
        })?;
        let item = unique_menu_item(&menu, target).ok_or_else(missing)?;
        self.press(menu.token(item)?)?;
        self.wait(CHAT, |view| ready(view, target))
    }

    fn new_chat(&self, target_model: &str) -> Result<Snapshot> {
        let first = self.read(&format!("发起新对话|{CHAT}"))?;
        if let Some(row) = first
            .rows()
            .find(|r| r.contains("发起新对话") && (r.contains("AXButton") || r.contains("AXPress")))
        {
            self.press(first.token(row)?)?;
        } else {
            let mut menu = self.win.clone();
            menu["path"] = json!(["文件", "发起新对话"]);
            self.driver.call("invoke_menu", menu, self.limit()?)?;
        }
        let mut chat = self.wait(CHAT, |view| {
            if view.by_id(MODE).is_some_and(|s| s.contains("切换到任务")) {
                Ok(())
            } else {
                base_ready(view)
            }
        })?;
        if let Some(row) = chat.by_id(MODE).filter(|s| s.contains("切换到任务")) {
            self.press(chat.token(row)?)?;
            chat = self.wait(CHAT, base_ready)?;
        }
        if dirty(&chat) {
            // AX writes can report an uncertain outcome. Only a fresh, clean input is safe.
            let _ = self.clear(&chat);
            chat = self.wait(CHAT, |view| {
                base_ready(view)?;
                if dirty(view) { Err(NO_TARGET) } else { Ok(()) }
            })?;
        }
        self.ensure_model(chat, target_model)
    }

    fn submit(&self, id: &str) -> Result<()> {
        let view = self.wait("send_button|AXTextArea", |view| {
            view.by_id("send_button").ok_or(NO_TARGET).map(|_| ())
        })?;
        self.press(view.token(view.by_id("send_button").ok_or(NO_TARGET)?)?)?;
        let mut start = Instant::now();
        let mut retried = false;
        let resend_after = Duration::from_millis(1500).min(self.retry / 2);
        let mut last = None;
        loop {
            let view = self.poll(
                "send_button|stop_button|AXTextArea",
                start,
                last,
                UNCONFIRMED,
            )?;
            let button = view.by_id("send_button");
            let value = view.input_value();
            // An empty transition frame alone is not evidence of delivery.
            if view.by_id("stop_button").is_some()
                || (view.complete()
                    && view.by_role("AXTextArea").is_some()
                    && value.map_or(button.is_none(), |text| !text.contains(id)))
            {
                return Ok(());
            }
            if !retried
                && view.complete()
                && start.elapsed() >= resend_after
                && let Some(row) = button
            {
                self.press(view.token(row)?)?;
                retried = true;
                start = Instant::now();
                last = None;
                continue;
            }
            last = Some(UNCONFIRMED);
        }
    }
}

pub(super) fn send(
    driver: &Driver,
    win: &Value,
    id: &str,
    text: &str,
    target_model: &str,
    deadline: Instant,
    retry: Duration,
) -> Result<()> {
    let ui = Ui {
        driver,
        win,
        deadline,
        retry,
    };
    let chat = ui.new_chat(target_model)?;
    let input = chat.token(chat.by_role("AXTextArea").ok_or(NO_TARGET)?)?;
    driver.call(
        "type_text",
        json!({"session":win["session"],"element_token":input,"text":text}),
        ui.limit()?,
    )?;
    let sent = ui.submit(id);
    if sent.is_err()
        && let Ok(view) = ui.read("AXTextArea|send_button")
        && view.input_value().is_none_or(|s| s.contains(id))
    {
        let _ = ui.clear(&view);
    }
    sent
}
