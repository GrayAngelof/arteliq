//! SQLite kanban. All conditions on ownership, dependencies and revisions are
//! checked inside write transactions, including claims by separate processes.
use crate::{Json, Result, events::Log, util::*};
use anyhow::{Context, bail, ensure};
use rusqlite::{
    Connection, Row, Transaction, TransactionBehavior, params, params_from_iter,
    types::{Value as Sql, ValueRef},
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::HashSet,
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

pub const STATES: [&str; 7] = [
    "todo",
    "ready",
    "running",
    "review",
    "done",
    "blocked",
    "cancelled",
];
const LISTS: [&str; 4] = ["criteria", "checks", "checks_confirm", "checks_pending"];

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct NewTask {
    pub id: String,
    pub title: String,
    pub body: String,
    pub kind: String,
    pub assignee: Option<String>,
    pub priority: i64,
    pub criteria: Vec<String>,
    pub checks: Vec<String>,
    pub depends_on: Vec<String>,
    pub created_by: String,
}
impl NewTask {
    pub fn work(title: &str) -> Self {
        Self {
            title: title.into(),
            ..Default::default()
        }
    }
    fn normalize(&mut self) -> Result<()> {
        if self.id.is_empty() {
            self.id = format!("t-{}", &uid()[..8]);
        }
        ensure!(
            component(&self.id) && self.id.len() <= 128,
            "Invalid task id"
        );
        ensure!(!self.title.trim().is_empty(), "Task title is empty");
        if self.kind.is_empty() {
            self.kind = "work".into();
        }
        if self.created_by.is_empty() {
            self.created_by = "manager".into();
        }
        ensure!(
            matches!(self.kind.as_str(), "goal" | "work"),
            "Invalid task kind"
        );
        let mut seen = HashSet::new();
        self.depends_on.retain(|x| seen.insert(x.clone()));
        Ok(())
    }
}
#[derive(Clone, Debug)]
pub struct Board {
    db: Arc<Mutex<Connection>>,
    log: Log,
}

fn row(r: &Row<'_>) -> rusqlite::Result<Json> {
    let mut obj = json!({});
    for (i, name) in r.as_ref().column_names().enumerate() {
        obj[name] = match r.get_ref(i)? {
            ValueRef::Null => Json::Null,
            ValueRef::Integer(n) => json!(n),
            ValueRef::Real(x) => json!(x),
            ValueRef::Text(b) if LISTS.contains(&name) => {
                if b.is_empty() {
                    json!([])
                } else {
                    serde_json::from_slice(b).map_err(|e| {
                        rusqlite::Error::FromSqlConversionFailure(
                            i,
                            rusqlite::types::Type::Text,
                            Box::new(e),
                        )
                    })?
                }
            }
            ValueRef::Text(b) | ValueRef::Blob(b) => json!(String::from_utf8_lossy(b)),
        };
    }
    Ok(obj)
}
fn rows(db: &Connection, query: &str, args: impl rusqlite::Params) -> Result<Vec<Json>> {
    let mut stmt = db.prepare_cached(query)?;
    let iter = stmt.query_map(args, row)?;
    Ok(iter.collect::<rusqlite::Result<Vec<_>>>()?)
}
fn values(db: &Connection, query: &str, arg: &str) -> Result<Vec<String>> {
    let mut stmt = db.prepare_cached(query)?;
    let iter = stmt.query_map([arg], |r| r.get(0))?;
    Ok(iter.collect::<rusqlite::Result<Vec<_>>>()?)
}
fn task(db: &Connection, id: &str) -> Result<Json> {
    db.query_row("SELECT * FROM tasks WHERE id=?", [id], row)
        .with_context(|| format!("Task not found: {id}"))
}
fn exists(db: &Connection, query: &str, args: impl rusqlite::Params) -> Result<bool> {
    Ok(db.prepare_cached(query)?.exists(args)?)
}
fn insert_dependency(tx: &Transaction<'_>, owner: &str, needs: &str) -> Result<()> {
    ensure!(owner != needs, "A task cannot depend on itself");
    for id in [owner, needs] {
        ensure!(
            exists(tx, "SELECT 1 FROM tasks WHERE id=?", [id])?,
            "Missing dependency {id}"
        );
    }
    let cycle=exists(tx,"WITH RECURSIVE before(id) AS (
        SELECT depends_on FROM deps WHERE task_id=?1 UNION SELECT d.depends_on FROM deps d JOIN before b ON d.task_id=b.id
    ) SELECT 1 FROM before WHERE id=?2",params![needs,owner])?;
    ensure!(!cycle, "Dependency cycle between {owner} and {needs}");
    tx.execute(
        "INSERT OR IGNORE INTO deps(task_id,depends_on) VALUES (?,?)",
        params![owner, needs],
    )?;
    Ok(())
}
fn col(name: &str, v: &Json) -> Result<Sql> {
    if LISTS.contains(&name) {
        ensure!(v.is_array(), "Expected a list for {name}");
        return Ok(Sql::Text(v.to_string()));
    }
    Ok(match v {
        Json::Null => Sql::Null,
        Json::Bool(b) => Sql::Integer(i64::from(*b)),
        Json::String(s) => Sql::Text(s.clone()),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Sql::Integer(i),
            None => Sql::Real(n.as_f64().context("Invalid number")?),
        },
        _ => bail!("Unexpected data for {name}"),
    })
}
const AVAILABLE: &str =
    "NOT EXISTS (SELECT 1 FROM deps d LEFT JOIN tasks parent ON d.depends_on=parent.id
    WHERE d.task_id=tasks.id AND (parent.id IS NULL OR parent.status NOT IN ('done','cancelled')))";

impl Board {
    pub fn open(path: &Path, log: Log) -> Result<Self> {
        let mut db = Connection::open(path)?;
        db.busy_timeout(Duration::from_secs(15))?;
        db.pragma_update(None, "journal_mode", "WAL")?;
        {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(include_str!("../data/board.sql"))?;
            for (table, key, spec) in [
                ("tasks", "checks_confirm", "TEXT NOT NULL DEFAULT '[]'"),
                ("tasks", "checks_pending", "TEXT NOT NULL DEFAULT '[]'"),
                ("runs", "cost_usd", "REAL NOT NULL DEFAULT 0"),
            ] {
                if !exists(
                    &tx,
                    &format!("SELECT 1 FROM pragma_table_info('{table}') WHERE name=?"),
                    [key],
                )? {
                    tx.execute(&format!("ALTER TABLE {table} ADD COLUMN {key} {spec}"), [])?;
                }
            }
            tx.commit()?;
        }
        Ok(Self {
            db: Arc::new(Mutex::new(db)),
            log,
        })
    }
    fn conn(&self) -> Result<MutexGuard<'_, Connection>> {
        self.db
            .lock()
            .map_err(|_| anyhow::anyhow!("Board database mutex poisoned"))
    }
    fn tx<T>(&self, f: impl FnOnce(&Transaction<'_>) -> Result<T>) -> Result<T> {
        let mut db = self.conn()?;
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let result = f(&tx)?;
        tx.commit()?;
        Ok(result)
    }
    pub fn get(&self, id: &str) -> Result<Json> {
        task(&*self.conn()?, id)
    }
    pub fn list(&self) -> Result<Vec<Json>> {
        rows(
            &*self.conn()?,
            "SELECT * FROM tasks ORDER BY priority DESC,created_at,rowid",
            [],
        )
    }
    pub fn work(&self, states: &[&str]) -> Result<Vec<Json>> {
        Ok(self
            .list()?
            .into_iter()
            .filter(|t| {
                t["kind"] == "work" && (states.is_empty() || states.contains(&string(&t["status"])))
            })
            .collect())
    }
    pub fn add(&self, t: NewTask) -> Result<String> {
        Ok(self.plan(vec![t])?.remove(0))
    }
    pub fn plan(&self, tasks: Vec<NewTask>) -> Result<Vec<String>> {
        self.install(tasks, None)
    }
    /// Replace a blocked task and redirect every dependent in the same transaction.
    pub fn split(&self, id: &str, tasks: Vec<NewTask>) -> Result<Vec<String>> {
        ensure!(!tasks.is_empty(), "Split cannot remove all work");
        self.install(tasks, Some(id))
    }
    fn install(&self, mut tasks: Vec<NewTask>, old: Option<&str>) -> Result<Vec<String>> {
        for t in &mut tasks {
            t.normalize()?;
        }
        self.tx(|tx|{
            for t in &tasks{
                tx.execute("INSERT INTO tasks (id,title,body,kind,status,assignee,priority,criteria,checks,created_by,created_at,updated_at)
                     VALUES (?1,?2,?3,?4,'todo',?5,?6,?7,?8,?9,?10,?10)",
                     params![t.id,t.title,t.body,t.kind,t.assignee,t.priority,json!(t.criteria).to_string(),json!(t.checks).to_string(),t.created_by,now()])?;
            }
            for t in &tasks{for d in &t.depends_on{ insert_dependency(tx,&t.id,d)?; }}
            if let Some(id) = old {
                ensure!(tx.execute("UPDATE tasks SET status='cancelled',revision=revision+1,updated_at=? WHERE id=? AND kind='work' AND status='blocked'",params![now(),id])?==1,"Only a blocked task can be split");
                let deps=values(tx,"SELECT depends_on FROM deps WHERE task_id=?",id)?;
                let users=values(tx,"SELECT task_id FROM deps WHERE depends_on=?",id)?;
                tx.execute("DELETE FROM deps WHERE depends_on=?",[id])?;
                for t in &tasks {
                    for dep in &deps {insert_dependency(tx,&t.id,dep)?;}
                    for user in &users {insert_dependency(tx,user,&t.id)?;}
                }
            }
            Ok(())
        })?;
        if let Some(id) = old {
            self.moved(id, "blocked", "cancelled", "manager")?;
        }
        for t in &tasks {
            self.log.emit("board/task_created",json!({"task_id":t.id,"title":t.title,"task_kind":t.kind,"assignee":t.assignee,
                "depends_on":t.depends_on,"criteria":t.criteria,"checks":t.checks,"created_by":t.created_by}))?;
        }
        Ok(tasks.into_iter().map(|x| x.id).collect())
    }
    pub fn deps(&self, id: &str) -> Result<Vec<String>> {
        values(
            &*self.conn()?,
            "SELECT depends_on FROM deps WHERE task_id=? ORDER BY depends_on",
            id,
        )
    }
    pub fn dependents(&self, id: &str) -> Result<Vec<String>> {
        values(
            &*self.conn()?,
            "SELECT task_id FROM deps WHERE depends_on=? ORDER BY rowid",
            id,
        )
    }
    pub fn add_dep(&self, id: &str, needs: &str) -> Result<()> {
        self.tx(|tx|{
            insert_dependency(tx,id,needs)?;
            tx.execute(&format!("UPDATE tasks SET status='todo', revision=revision+1 WHERE id=? AND status='ready' AND NOT ({AVAILABLE})"),[id])?;
            Ok(())
        })
    }
    pub fn remove_dep(&self, id: &str, needs: &str) -> Result<()> {
        self.tx(|tx| {
            tx.execute(
                "DELETE FROM deps WHERE task_id=? AND depends_on=?",
                params![id, needs],
            )?;
            Ok(())
        })
    }
    pub fn update(&self, id: &str, fields: Json) -> Result<Json> {
        self.change(id, None, "manager", fields)
    }
    pub fn change(
        &self,
        id: &str,
        expected: Option<u64>,
        actor: &str,
        mut fields: Json,
    ) -> Result<Json> {
        let obj = fields.as_object_mut().context("Expected update fields")?;
        if let Some(s) = obj.get("status") {
            ensure!(STATES.contains(&string(s)), "Invalid task status");
            if s == "running" {
                obj.entry("started_at").or_insert_with(|| json!(now()));
            } else if s == "done" {
                obj.entry("completed_at").or_insert_with(|| json!(now()));
            }
        }
        let mut assignments = Vec::new();
        let mut args = Vec::new();
        for (k, v) in obj.iter() {
            ensure!(
                matches!(
                    k.as_str(),
                    "title"
                        | "body"
                        | "status"
                        | "assignee"
                        | "priority"
                        | "criteria"
                        | "checks"
                        | "result"
                        | "evidence"
                        | "attempts"
                        | "no_progress"
                        | "backoff_until"
                        | "needs_human"
                        | "checks_confirm"
                        | "checks_pending"
                        | "started_at"
                        | "completed_at"
                ),
                "Unknown task field {k}"
            );
            assignments.push(format!("{k}=?"));
            args.push(col(k, v)?);
        }
        ensure!(!assignments.is_empty(), "No changes");
        args.extend([Sql::Real(now()), Sql::Text(id.into())]);
        let (before, after) = self.tx(|tx| {
            let old = task(tx, id)?;
            if let Some(rev) = expected {
                ensure!(number(&old["revision"]) == rev, "Stale revision for {id}");
            }
            tx.execute(
                &format!(
                    "UPDATE tasks SET {},updated_at=?,revision=revision+1 WHERE id=?",
                    assignments.join(",")
                ),
                params_from_iter(args),
            )?;
            Ok((old, task(tx, id)?))
        })?;
        if before["status"] != after["status"] {
            self.moved(
                id,
                string(&before["status"]),
                string(&after["status"]),
                actor,
            )?;
        }
        obj.remove("status");
        if !obj.is_empty() {
            self.log.emit(
                "board/task_updated",
                json!({"task_id":id,"actor":actor,"fields":obj}),
            )?;
        }
        Ok(after)
    }
    fn moved(&self, id: &str, from: &str, to: &str, actor: &str) -> Result<()> {
        self.log.emit(
            "board/task_moved",
            json!({"task_id":id,"frm":from,"to":to,"actor":actor}),
        )?;
        Ok(())
    }
    pub fn claim(&self, id: &str, worker: &str) -> Result<bool> {
        let won=self.tx(|tx|Ok(tx.execute(&format!("UPDATE tasks SET status='running',assignee=?1,started_at=COALESCE(started_at,?2),updated_at=?2,revision=revision+1
                WHERE id=?3 AND status='ready' AND backoff_until<=?2 AND {AVAILABLE}"),params![worker,now(),id])?==1))?;
        if won {
            self.moved(id, "ready", "running", worker)?;
        }
        Ok(won)
    }
    pub fn refresh(&self) -> Result<Vec<String>> {
        let ids=self.tx(|tx|{
            let query=format!("UPDATE tasks SET status='ready',revision=revision+1,updated_at=? WHERE kind='work' AND status='todo' AND {AVAILABLE} RETURNING id");
            let mut st=tx.prepare(&query)?;
            Ok(st.query_map([now()],|r|r.get::<_,String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for id in &ids {
            self.moved(id, "todo", "ready", "board")?;
        }
        Ok(ids)
    }
    pub fn comment(&self, id: &str, author: &str, body: &str) -> Result<()> {
        self.tx(|tx| {
            task(tx, id)?;
            tx.execute(
                "INSERT INTO comments(task_id,author,body,created_at) VALUES(?,?,?,?)",
                params![id, author, body, now()],
            )?;
            Ok(())
        })?;
        self.log.emit(
            "board/comment",
            json!({"task_id":id,"author":author,"body":body}),
        )?;
        Ok(())
    }
    pub fn comments(&self, id: &str) -> Result<Vec<Json>> {
        rows(
            &*self.conn()?,
            "SELECT * FROM comments WHERE task_id=? ORDER BY id",
            [id],
        )
    }
    pub fn start_run(&self, id: &str, worker: &str) -> Result<i64> {
        let run=self.tx(|tx|{
            task(tx,id)?;
            tx.execute("INSERT INTO runs(task_id,worker,status,heartbeat,started_at) VALUES (?1,?2,'running',?3,?3)",params![id,worker,now()])?;
            Ok(tx.last_insert_rowid())
        })?;
        self.log.emit(
            "run/started",
            json!({"task_id":id,"worker":worker,"run_id":run}),
        )?;
        Ok(run)
    }
    pub fn heartbeat(&self, run: i64, turns: u64, calls: u64) -> Result<()> {
        self.conn()?.execute(
            "UPDATE runs SET heartbeat=?,turns=?,tool_calls=? WHERE id=? AND status='running'",
            params![now(), i64::try_from(turns)?, i64::try_from(calls)?, run],
        )?;
        Ok(())
    }
    pub fn finish_run(&self, run: i64, status: &str, summary: &str, counters: &Json) -> Result<()> {
        let n = |key: &str| i64::try_from(number(&counters[key]));
        let changed=self.conn()?.execute("UPDATE runs SET status=?,summary=?,ended_at=?,turns=?,tool_calls=?,tokens_in=?,tokens_out=?,cost_usd=? WHERE id=? AND status='running'",
            params![status,summary,now(),n("turns")?,n("tool_calls")?,n("tokens_in")?,n("tokens_out")?,counters["cost_usd"].as_f64().unwrap_or_default(),run])?;
        ensure!(changed == 1, "No running attempt {run}");
        let mut event = counters.clone();
        merge(
            &mut event,
            json!({"run_id":run,"status":status,"summary":clip(summary,2000)}),
        );
        self.log.emit("run/finished", event)?;
        Ok(())
    }
    pub fn runs(&self) -> Result<Vec<Json>> {
        rows(&*self.conn()?, "SELECT * FROM runs ORDER BY id", [])
    }
    pub fn stale_runs(&self, older_than: f64) -> Result<Vec<Json>> {
        rows(
            &*self.conn()?,
            "SELECT * FROM runs WHERE status='running' AND heartbeat<?",
            [now() - older_than],
        )
    }
    pub fn snapshot(&self) -> Result<Json> {
        let mut db = self.conn()?;
        let tx = db.transaction()?;
        let mut tasks = rows(
            &tx,
            "SELECT * FROM tasks ORDER BY priority DESC,created_at,rowid",
            [],
        )?;
        let mut counts = json!({});
        for key in STATES {
            counts[key] = json!(0);
        }
        for t in &mut tasks {
            let id = string(&t["id"]).to_owned();
            let status = string(&t["status"]);
            counts[status] = json!(number(&counts[status]) + 1);
            t["depends_on"] = json!(values(
                &tx,
                "SELECT depends_on FROM deps WHERE task_id=? ORDER BY depends_on",
                &id
            )?);
            t["comments"] = Json::Array(rows(
                &tx,
                "SELECT * FROM comments WHERE task_id=? ORDER BY id",
                [&id],
            )?);
            t["runs"] = Json::Array(rows(
                &tx,
                "SELECT * FROM runs WHERE task_id=? ORDER BY id",
                [&id],
            )?);
        }
        tx.commit()?;
        Ok(json!({"counts":counts,"tasks":tasks}))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn board(t: &Path) -> Board {
        Board::open(&t.join("board.db"), Log::new(t.join("events.jsonl"))).unwrap()
    }
    fn named(id: &str, needs: &str) -> NewTask {
        NewTask {
            id: id.into(),
            depends_on: needs.split_whitespace().map(str::to_owned).collect(),
            ..NewTask::work(id)
        }
    }
    #[test]
    fn atomic_dag_and_cas() -> Result<()> {
        let t = tempfile::tempdir()?;
        let b = board(t.path());
        assert!(b.plan(vec![named("a", "b"), named("b", "a")]).is_err());
        assert!(b.list()?.is_empty());
        assert!(b.add(named("a", "x")).is_err());
        b.plan(vec![named("c", "a b"), named("b", "a"), named("a", "")])?;
        assert_eq!(b.refresh()?, ["a"]);
        assert!(b.add_dep("a", "c").is_err());
        assert!(
            b.change("a", Some(1), "owner", json!({"status":"done"}))
                .is_err()
        );
        b.change("a", Some(2), "owner", json!({"status":"done"}))?;
        assert_eq!(b.refresh()?, ["b"]);
        b.update("b", json!({"status":"cancelled"}))?;
        assert_eq!(b.refresh()?, ["c"]);
        b.update("c", json!({"backoff_until":now()+60.0}))?;
        assert!(!b.claim("c", "w")?);
        assert!(b.update("c", json!({"id":"new"})).is_err());
        Ok(())
    }
    #[test]
    fn one_winner_across_connections() -> Result<()> {
        let t = tempfile::tempdir()?;
        let b = board(t.path());
        b.add(named("a", ""))?;
        b.refresh()?;
        let boards: Vec<_> = (0..12).map(|_| board(t.path())).collect();
        let wins = std::thread::scope(|s| {
            let hs: Vec<_> = boards
                .into_iter()
                .map(|b| s.spawn(move || b.claim("a", "w").unwrap()))
                .collect();
            hs.into_iter()
                .map(|h| h.join().unwrap())
                .filter(|won| *won)
                .count()
        });
        assert_eq!(wins, 1);
        let run = b.start_run("a", "w")?;
        assert!(b.heartbeat(run, u64::MAX, 3).is_err());
        assert!(
            b.finish_run(
                run,
                "submitted",
                "oversized",
                &json!({"tokens_in":u64::MAX})
            )
            .is_err()
        );
        b.heartbeat(run, 2, 3)?;
        assert_eq!(b.stale_runs(-1.0)?.len(), 1);
        b.finish_run(run, "submitted", "ok", &json!({"turns":4,"tokens_in":123}))?;
        assert!(b.finish_run(run, "error", "late", &json!({})).is_err());
        b.comment("a", "w", "done")?;
        let snapshot = b.snapshot()?;
        assert_eq!(snapshot["counts"]["running"], 1);
        assert_eq!(snapshot["tasks"][0]["runs"][0]["tokens_in"], 123);
        assert_eq!(snapshot["tasks"][0]["comments"][0]["body"], "done");
        Ok(())
    }
}
