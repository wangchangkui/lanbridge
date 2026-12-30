use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use uuid::Uuid;

use crate::ai_agent::{extract_json_object, AiAgentService};
use crate::cron_util::{describe_cron_zh, next_run_after, validate_cron};
use crate::db::{AiSchedule, AiScheduleRun, Database};
use crate::events::EventBus;

const CREATE_SYSTEM_PROMPT: &str = r#"你是 LanBridge 的定时任务规划助手。
用户会用自然语言描述一个需要电脑 AI 定时自动执行的任务。
请你将其解析并只输出一个合法 JSON 对象（不要输出 Markdown 代码块）：
{
  "title": "简短中文标题（6到18字）",
  "instruction": "交给电脑 AI 代理执行的清晰、完整中文指令",
  "cron": "标准 5 段 Cron 表达式：分 时 日 月 周（0=周日, 1=周一...6=周六）",
  "schedule_text": "简短中文周期描述，例如：每 30 分钟、每天 09:00"
}
若无法理解，输出 {"error": "简短中文原因"}。"#;

const MODIFY_SYSTEM_PROMPT: &str = r#"你是 LanBridge 的定时任务修改助手。
你会收到现有任务 JSON 与修改要求，请只输出一个合法 JSON 对象：
{
  "title": "更新后的简短中文标题",
  "instruction": "更新后的清晰中文执行指令",
  "cron": "标准 5 段 Cron 表达式",
  "schedule_text": "简短中文周期描述",
  "change_summary": "一句话说明修改内容"
}
只改时间时保留原 instruction 与 title；只改内容时保留原 cron 与 schedule_text；若无效输出 {"error": "原因"}。"#;

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs_f64()
}

#[derive(Clone)]
pub struct AiSchedulerService {
    db: Database,
    ai: AiAgentService,
    bus: EventBus,
    running: Arc<AtomicBool>,
    queue: Arc<Mutex<VecDeque<(String, String)>>>, // (schedule_id, trigger)
    active_run: Arc<Mutex<Option<(String, i64, String)>>>, // (schedule_id, run_id, task_id)
}

impl AiSchedulerService {
    pub fn new(db: Database, ai: AiAgentService, bus: EventBus, start_loop: bool) -> Self {
        let svc = Self {
            db,
            ai,
            bus,
            running: Arc::new(AtomicBool::new(false)),
            queue: Arc::new(Mutex::new(VecDeque::new())),
            active_run: Arc::new(Mutex::new(None)),
        };
        // Skip expired cycles on startup so rebooting never storms missed runs!
        svc.roll_forward_expired_on_boot();
        if start_loop {
            svc.start();
        }
        svc
    }

    fn roll_forward_expired_on_boot(&self) {
        let now = now_f64();
        let tasks = self.db.list_ai_schedules().unwrap_or_default();
        for t in tasks {
            if !t.enabled {
                continue;
            }
            if let Some(nr) = t.next_run_at {
                if nr <= now {
                    if let Ok(fresh) = next_run_after(&t.cron_expr, now) {
                        let _ = self.db.update_ai_schedule_fields(
                            &t.id,
                            None,
                            None,
                            None,
                            None,
                            None,
                            Some(Some(fresh)),
                            None,
                            None,
                            None,
                            None,
                            None,
                        );
                    }
                }
            } else if let Ok(fresh) = next_run_after(&t.cron_expr, now) {
                let _ = self.db.update_ai_schedule_fields(
                    &t.id,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(Some(fresh)),
                    None,
                    None,
                    None,
                    None,
                    None,
                );
            }
        }
    }

    pub fn start(&self) {
        if self.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let svc = self.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(2));
            while svc.running.load(Ordering::Relaxed) {
                ticker.tick().await;
                svc.tick_once().await;
            }
        });
    }

    pub fn stop(&self) {
        self.running.store(false, Ordering::SeqCst);
    }

    fn sync_active_run(&self) {
        let tracked = self.active_run.lock().unwrap().clone();
        let Some((schedule_id, run_id, task_id)) = tracked else {
            return;
        };
        let status = self.ai.get_status();
        let cur_tid = status.get("task_id").and_then(|v| v.as_str()).unwrap_or("");
        let active = status.get("active").and_then(|v| v.as_bool()).unwrap_or(false);
        if active && cur_tid == task_id {
            return;
        }
        let state = status.get("state").and_then(|v| v.as_str()).unwrap_or("completed");
        let final_status = match state {
            "error" | "failed" => "error",
            "stopped" => "stopped",
            _ => "completed",
        };
        let summary = status.get("summary").and_then(|v| v.as_str()).unwrap_or("");
        let error = status.get("error").and_then(|v| v.as_str()).unwrap_or("");
        self.db
            .update_ai_schedule_run(run_id, final_status, summary, error);
        let _ = self.db.update_ai_schedule_fields(
            &schedule_id,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(final_status),
            Some(summary),
            Some(error),
            None,
        );
        *self.active_run.lock().unwrap() = None;
        self.bus
            .publish("ai_schedules_updated", &json!({ "id": schedule_id }));
    }

    pub fn enrich_task(&self, item: &AiSchedule) -> Value {
        let mut v = serde_json::to_value(item).unwrap_or_else(|_| json!({}));
        let active_id = self
            .active_run
            .lock()
            .unwrap()
            .as_ref()
            .map(|(sid, _, _)| sid.clone());
        let is_running = self.ai.is_active() && active_id.as_deref() == Some(item.id.as_str());
        let is_queued = self.queue.lock().unwrap().iter().any(|(id, _)| id == &item.id);
        if let Some(obj) = v.as_object_mut() {
            obj.insert("is_running".to_string(), json!(is_running));
            obj.insert("is_queued".to_string(), json!(is_queued));
        }
        v
    }

    async fn tick_once(&self) {
        self.sync_active_run();
        let now = now_f64();
        let tasks = self.db.list_ai_schedules().unwrap_or_default();
        for t in tasks {
            if !t.enabled {
                continue;
            }
            if let Some(nr) = t.next_run_at {
                if nr <= now {
                    // Advance next_run_at first so we never double-enqueue the same cycle.
                    let next_ts = next_run_after(&t.cron_expr, now).ok();
                    let _ = self.db.update_ai_schedule_fields(
                        &t.id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(next_ts),
                        None,
                        None,
                        None,
                        None,
                        None,
                    );
                    let mut q = self.queue.lock().unwrap();
                    if !q.iter().any(|(id, _)| id == &t.id) {
                        q.push_back((t.id, "cron".to_string()));
                    }
                }
            }
        }

        // Concurrency mutex: run at most one scheduled task at a time when the agent is idle.
        if self.ai.is_active() {
            return;
        }
        let next_item = self.queue.lock().unwrap().pop_front();
        if let Some((schedule_id, trigger)) = next_item {
            let _ = self.dispatch_schedule(&schedule_id, &trigger);
        }
    }

    fn dispatch_schedule(&self, schedule_id: &str, trigger: &str) -> Result<AiSchedule, String> {
        let item = self
            .db
            .get_ai_schedule(schedule_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "定时任务不存在".to_string())?;
        let run = self
            .db
            .add_ai_schedule_run(schedule_id, "", trigger, "running", "", "")
            .map_err(|e| e.to_string())?;
        match self.ai.start_task(&item.instruction, item.monitor_id) {
            Ok(snap) => {
                let tid = snap["task_id"].as_str().unwrap_or("").to_string();
                *self.active_run.lock().unwrap() = Some((schedule_id.to_string(), run.id, tid.clone()));
                self.db
                    .update_ai_schedule_run(run.id, "running", &format!("已启动任务 {tid}"), "");
                let updated = self
                    .db
                    .update_ai_schedule_fields(
                        schedule_id,
                        None,
                        None,
                        None,
                        None,
                        None,
                        None,
                        Some(now_f64()),
                        Some("running"),
                        None,
                        Some(""),
                        Some(item.run_count + 1),
                    )
                    .ok()
                    .flatten()
                    .unwrap_or(item);
                self.bus.publish("ai_schedules_updated", &json!({ "id": schedule_id }));
                Ok(updated)
            }
            Err(err) => {
                self.db.update_ai_schedule_run(run.id, "skipped", "", &err);
                let _ = self.db.update_ai_schedule_fields(
                    schedule_id,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some("skipped"),
                    None,
                    Some(&err),
                    None,
                );
                Err(err)
            }
        }
    }

    pub fn list_tasks(&self) -> Vec<AiSchedule> {
        self.db.list_ai_schedules().unwrap_or_default()
    }

    pub fn list_tasks_json(&self) -> Vec<Value> {
        self.sync_active_run();
        self.list_tasks()
            .iter()
            .map(|t| self.enrich_task(t))
            .collect()
    }

    pub fn get_runs(&self, schedule_id: &str, limit: usize) -> Vec<AiScheduleRun> {
        self.db
            .list_ai_schedule_runs(schedule_id, limit)
            .unwrap_or_default()
    }

    pub async fn create_from_nl(
        &self,
        prompt: &str,
        monitor_id: i64,
    ) -> Result<AiSchedule, String> {
        let clean = prompt.trim();
        if clean.is_empty() {
            return Err("请输入定时任务描述".to_string());
        }
        let raw = self
            .ai
            .call_text_model(CREATE_SYSTEM_PROMPT, clean, None)
            .await?;
        let obj = extract_json_object(&raw)?;
        if let Some(err) = obj.get("error").and_then(|v| v.as_str()) {
            return Err(err.to_string());
        }
        let cron_raw = obj["cron"].as_str().unwrap_or("0 9 * * *");
        let cron_expr = validate_cron(cron_raw)?;
        let title = obj["title"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or("AI 定时任务")
            .trim()
            .to_string();
        let instruction = obj["instruction"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(clean)
            .trim()
            .to_string();
        let schedule_text = obj["schedule_text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| describe_cron_zh(&cron_expr));
        let next_run = next_run_after(&cron_expr, now_f64())?;
        let id = format!("sch_{}", &Uuid::new_v4().simple().to_string()[..10]);
        let item = self
            .db
            .create_ai_schedule(
                &id,
                &title,
                &instruction,
                clean,
                &cron_expr,
                &schedule_text,
                Some(next_run),
                true,
                monitor_id,
            )
            .map_err(|e| e.to_string())?;
        self.bus.publish("ai_schedules_updated", &json!({ "id": id }));
        Ok(item)
    }

    pub async fn modify_from_nl(
        &self,
        schedule_id: &str,
        instruction: &str,
    ) -> Result<(AiSchedule, String), String> {
        let existing = self
            .db
            .get_ai_schedule(schedule_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "NOT_FOUND".to_string())?;
        let prompt = format!(
            "现有任务：{}\n修改要求：{}",
            json!({
                "title": existing.title,
                "instruction": existing.instruction,
                "cron": existing.cron_expr,
                "schedule_text": existing.schedule_text,
            }),
            instruction.trim()
        );
        let raw = self
            .ai
            .call_text_model(MODIFY_SYSTEM_PROMPT, &prompt, None)
            .await?;
        let obj = extract_json_object(&raw)?;
        if let Some(err) = obj.get("error").and_then(|v| v.as_str()) {
            return Err(err.to_string());
        }
        let cron_expr = validate_cron(obj["cron"].as_str().unwrap_or(&existing.cron_expr))?;
        let title = obj["title"].as_str().unwrap_or(&existing.title).trim();
        let new_inst = obj["instruction"]
            .as_str()
            .unwrap_or(&existing.instruction)
            .trim();
        let schedule_text = obj["schedule_text"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(String::from)
            .unwrap_or_else(|| describe_cron_zh(&cron_expr));
        let summary = obj["change_summary"]
            .as_str()
            .unwrap_or("已更新定时任务")
            .to_string();
        let next_run = if existing.enabled {
            Some(next_run_after(&cron_expr, now_f64())?)
        } else {
            None
        };
        let updated = self
            .db
            .update_ai_schedule_fields(
                schedule_id,
                Some(title),
                Some(new_inst),
                Some(&cron_expr),
                Some(&schedule_text),
                None,
                Some(next_run),
                None,
                None,
                None,
                None,
                None,
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "NOT_FOUND".to_string())?;
        self.bus
            .publish("ai_schedules_updated", &json!({ "id": schedule_id }));
        Ok((updated, summary))
    }

    pub fn update_manual(
        &self,
        schedule_id: &str,
        title: &str,
        instruction: &str,
        cron_expr: &str,
    ) -> Result<AiSchedule, String> {
        let existing = self
            .db
            .get_ai_schedule(schedule_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "NOT_FOUND".to_string())?;
        let cron_clean = validate_cron(if cron_expr.trim().is_empty() {
            &existing.cron_expr
        } else {
            cron_expr
        })?;
        let st = describe_cron_zh(&cron_clean);
        let next_run = if existing.enabled {
            Some(next_run_after(&cron_clean, now_f64())?)
        } else {
            None
        };
        let updated = self
            .db
            .update_ai_schedule_fields(
                schedule_id,
                Some(if title.trim().is_empty() {
                    &existing.title
                } else {
                    title.trim()
                }),
                Some(if instruction.trim().is_empty() {
                    &existing.instruction
                } else {
                    instruction.trim()
                }),
                Some(&cron_clean),
                Some(&st),
                None,
                Some(next_run),
                None,
                None,
                None,
                None,
                None,
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "NOT_FOUND".to_string())?;
        self.bus
            .publish("ai_schedules_updated", &json!({ "id": schedule_id }));
        Ok(updated)
    }

    pub fn set_enabled(&self, schedule_id: &str, enabled: bool) -> Result<AiSchedule, String> {
        let existing = self
            .db
            .get_ai_schedule(schedule_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "NOT_FOUND".to_string())?;
        let next_run = if enabled {
            Some(next_run_after(&existing.cron_expr, now_f64())?)
        } else {
            None
        };
        let updated = self
            .db
            .update_ai_schedule_fields(
                schedule_id,
                None,
                None,
                None,
                None,
                Some(enabled),
                Some(next_run),
                None,
                None,
                None,
                None,
                None,
            )
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "NOT_FOUND".to_string())?;
        self.bus
            .publish("ai_schedules_updated", &json!({ "id": schedule_id }));
        Ok(updated)
    }

    pub fn run_now(&self, schedule_id: &str) -> Result<AiSchedule, String> {
        self.dispatch_schedule(schedule_id, "manual")
    }

    pub fn delete_task(&self, schedule_id: &str) -> bool {
        let ok = self.db.delete_ai_schedule(schedule_id).unwrap_or(false);
        if ok {
            self.bus
                .publish("ai_schedules_updated", &json!({ "deleted": schedule_id }));
        }
        ok
    }
}
