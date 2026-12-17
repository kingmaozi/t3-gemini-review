use crate::{
    Result,
    store::{self, Store},
};
use serde_json::{Value, json};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub(crate) fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}
pub(crate) struct Timing {
    started_at_ms: u128,
    start: Instant,
    slot: Option<(usize, Instant)>,
    sent: Option<Instant>,
    model: String,
}
impl Timing {
    pub fn new(model: &str) -> Self {
        Self {
            started_at_ms: now_ms(),
            start: Instant::now(),
            slot: None,
            sent: None,
            model: model.to_owned(),
        }
    }
    pub fn acquired(&mut self, index: usize) {
        self.slot = Some((index, Instant::now()));
    }
    pub fn dispatched(&mut self) {
        self.sent = Some(Instant::now());
    }
    pub fn timeout_code(&self) -> &'static str {
        if self.slot.is_none() {
            "QUEUE_TIMEOUT"
        } else if self.sent.is_none() {
            "DISPATCH_TIMEOUT"
        } else {
            "RUN_TIMEOUT"
        }
    }
    pub fn finish(
        &self,
        store: &Store,
        id: &str,
        task: &Value,
        result: &Result<Value>,
    ) -> Result<()> {
        let end = Instant::now();
        let sent = self.sent.unwrap_or(end);
        let acquired = self.slot.map_or(end, |(_, at)| at);
        let err = result.as_ref().err();
        let code = match err {
            None => "OK",
            Some(e) => match e.0 {
                4 => self.timeout_code(),
                5 => "DRIVER_UNAVAILABLE",
                11 => "SENSITIVE",
                _ => e.1,
            },
        };
        let data = json!({
            "taskId":id, "kind":task["kind"], "mode":task["mode"], "model":&self.model,
            "startedAtMs":self.started_at_ms,"slotIndex":self.slot.map(|(i,_)|i),
            "queueWaitMs":(acquired-self.start).as_millis(),
            "dispatchMs":(sent-acquired).as_millis(),"modelRunMs":(end-sent).as_millis(),
            "exitCode":err.map_or(0,|e|e.0),"errorCode":code,"rawError":err.map(|e|e.1),
            "terminalState":match err.map(|e|e.0){None=>"completed",Some(4)=>"timeout",_=>"failed"}
        });
        store::atomic(
            &store.home.join(format!("telemetry/{id}.json")),
            &serde_json::to_vec(&data)?,
        )
    }
}
pub(crate) fn record(
    store: &Store,
    id: &str,
    name: &str,
    start: Instant,
    rejected: bool,
) -> Result<()> {
    let dir = store.home.join("telemetry");
    let _guard = store::lock(&dir.join(format!("{id}.mcp.lock")))?;
    let path = dir.join(format!("{id}.mcp.json"));
    let mut data: Value = if path.try_exists()? {
        serde_json::from_reader(store::read_regular(&path)?)?
    } else {
        json!({"toolCounts":{},"toolMs":{},"stageAttempts":0,"stageRejects":0,"submitAttempts":0})
    };
    fn add(v: &mut Value, n: u64) {
        *v = json!(v.as_u64().unwrap_or(0).saturating_add(n));
    }
    add(&mut data["toolCounts"][name], 1);
    add(
        &mut data["toolMs"][name],
        start.elapsed().as_millis() as u64,
    );
    if name == "advise_stage_edits" {
        add(&mut data["stageAttempts"], 1);
        if rejected {
            add(&mut data["stageRejects"], 1);
        }
    }
    if name.ends_with("_submit_result") {
        add(&mut data["submitAttempts"], 1);
    }
    data["lastActivityAtMs"] = json!(now_ms());
    store::atomic(&path, &serde_json::to_vec(&data)?)
}
