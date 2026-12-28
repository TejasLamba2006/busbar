use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Obj, Repo, now_utc};
use crate::{Result, SqlExt};

/// Proxy pool routing configuration, with JSON fields retained verbatim.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPool {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing)]
    pub is_active: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub urls: Vec<String>,
    #[serde(default)]
    pub strategy: String,
    #[serde(default)]
    pub r#type: String,
    #[serde(default)]
    pub no_proxy: String,
    #[serde(default)]
    pub strict_proxy: bool,
    #[serde(skip)]
    index: AtomicU64,
    #[serde(flatten)]
    pub extra: Obj,
}

impl ProxyPool {
    /// Select next URL by round-robin.
    pub fn next_url(&self) -> &str {
        if self.urls.is_empty() {
            ""
        } else {
            &self.urls[self.index.fetch_add(1, Ordering::Relaxed).wrapping_add(1) as usize
                % self.urls.len()]
        }
    }
    /// Whether this pool denotes a supported edge relay.
    pub fn is_edge_relay(&self) -> bool {
        matches!(
            self.r#type.as_str(),
            "vercel" | "cloudflare" | "deno" | "netlify"
        ) || (self.r#type.is_empty() || self.r#type == "http")
            && self.urls.iter().any(|u| is_edge_relay_url(u))
    }
}

/// Detect hosted relay URLs by platform hostname or Netlify relay path.
pub fn is_edge_relay_url(raw: &str) -> bool {
    let host = raw
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(raw)
        .split(['/', ':', '?', '#'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    ["vercel.app", "workers.dev", "deno.dev", "netlify.app"]
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
        || raw
            .to_ascii_lowercase()
            .split(['?', '#'])
            .next()
            .unwrap_or("")
            .ends_with("/.netlify/functions/relay")
}

/// JSON payload stored by dashboard when creating one proxy pool.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyPoolData {
    pub name: String,
    pub proxy_url: String,
    pub no_proxy: String,
    pub r#type: String,
    pub strict_proxy: bool,
    pub last_tested_at: Option<String>,
    pub last_error: Option<String>,
    #[serde(skip_serializing)]
    pub is_active: Option<bool>,
}

impl Repo {
    fn invalidate_active_pool_ids(&self) {
        *self.active_pool_ids.write() = None;
    }

    /// Return active proxy pools with usable URLs, cached until a pool mutation.
    pub fn active_pool_ids(&self) -> Result<std::sync::Arc<[String]>> {
        let mut cache = self.active_pool_ids.write();
        if let Some(ids) = cache.as_ref() {
            return Ok(ids.clone());
        }
        let ids = self.db().with(|c| {
            let mut stmt = c
                .prepare("SELECT id,data FROM proxyPools WHERE isActive=1 ORDER BY createdAt ASC")
                .db()?;
            let rows = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })
                .db()?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, raw) = row.db()?;
                let Ok(payload) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let usable = payload
                    .get("urls")
                    .and_then(Value::as_array)
                    .is_some_and(|urls| {
                        urls.iter()
                            .any(|url| url.as_str().is_some_and(|url| !url.trim().is_empty()))
                    })
                    || payload
                        .get("proxyUrl")
                        .and_then(Value::as_str)
                        .is_some_and(|url| !url.trim().is_empty());
                if usable {
                    ids.push(id);
                }
            }
            Ok(ids)
        })?;
        let ids: std::sync::Arc<[String]> = ids.into();
        *cache = Some(ids.clone());
        Ok(ids)
    }

    /// Read proxy pool configuration.
    pub fn get_proxy_pool(&self, id: &str) -> Result<Option<ProxyPool>> {
        self.db().with(|c| {
            let row = c
                .query_row(
                    "SELECT data,isActive FROM proxyPools WHERE id = ?",
                    [id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)),
                )
                .optional()
                .db()?;
            row.map(|(raw, active)| {
                let v: Value = serde_json::from_str(&raw)?;
                let fallback = v
                    .as_object()
                    .and_then(|object| object.get("proxyUrl"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let mut pool: ProxyPool = serde_json::from_value(v)?;
                pool.id = id.to_owned();
                pool.is_active = active != 0;
                if pool.urls.is_empty()
                    && let Some(u) = fallback
                {
                    pool.urls.push(u)
                }
                if pool.r#type.is_empty() {
                    pool.r#type = "http".into()
                }
                if pool.strategy.is_empty() {
                    pool.strategy = "round-robin".into()
                }
                Ok(pool)
            })
            .transpose()
        })
    }

    /// List pools in creation order with configuration fields expanded.
    pub fn list_proxy_pools(&self) -> Result<Vec<ProxyPool>> {
        self.db().with(|c| {
            let mut stmt = c
                .prepare("SELECT id,data,isActive,testStatus,createdAt,updatedAt FROM proxyPools ORDER BY createdAt DESC")
                .db()?;
            let rows = stmt
                .query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, Option<String>>(3)?.unwrap_or_default(),
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                    ))
                })
                .db()?;
            let mut pools = Vec::new();
            for row in rows {
                let (id, raw, active, test_status, created_at, updated_at) = row.db()?;
                let mut pool: ProxyPool = serde_json::from_str(&raw)?;
                pool.extra.insert("testStatus".into(), Value::String(test_status));
                pool.extra.insert("createdAt".into(), Value::String(created_at));
                pool.extra.insert("updatedAt".into(), Value::String(updated_at));
                if pool.urls.is_empty()
                    && let Some(url) = pool
                        .extra
                        .remove("proxyUrl")
                        .and_then(|value| value.as_str().map(str::to_owned))
                {
                    pool.urls.push(url);
                }
                pool.id = id;
                pool.is_active = active != 0;
                if pool.strategy.is_empty() {
                    pool.strategy = "round-robin".into()
                }
                if pool.r#type.is_empty() {
                    pool.r#type = "http".into()
                }
                pools.push(pool);
            }
            Ok(pools)
        })
    }

    pub fn list_proxy_pool_rows(&self) -> Result<Vec<Obj>> {
        self.db().with(|conn| {
            let mut stmt = conn.prepare("SELECT id,isActive,testStatus,data,createdAt,updatedAt FROM proxyPools ORDER BY createdAt DESC").db()?;
            let rows = stmt.query_map([], |row| Ok((row.get::<_,String>(0)?,row.get::<_,i64>(1)?,row.get::<_,Option<String>>(2)?,row.get::<_,String>(3)?,row.get::<_,String>(4)?,row.get::<_,String>(5)?))).db()?;
            let mut pools=Vec::new();
            for row in rows {
                let (id,active,status,raw,created,updated)=row.db()?;
                let mut payload=serde_json::from_str::<Obj>(&raw).unwrap_or_default();
                payload.insert("id".into(),Value::String(id));
                payload.insert("isActive".into(),Value::Bool(active!=0));
                payload.insert("testStatus".into(),Value::String(status.unwrap_or_default()));
                payload.insert("createdAt".into(),Value::String(created));
                payload.insert("updatedAt".into(),Value::String(updated));
                pools.push(payload);
            }
            Ok(pools)
        })
    }

    /// Insert dashboard pool data and return dashboard-compatible row shape.
    pub fn insert_proxy_pool_data(&self, data: &ProxyPoolData) -> Result<Obj> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let now = now_utc();
        let active = data.is_active.unwrap_or(true);
        let raw = serde_json::to_string(data)?;
        self.db().with(|conn| {
            conn.execute(
                "INSERT INTO proxyPools (id,isActive,testStatus,data,createdAt,updatedAt) VALUES (?, ?, 'unknown', ?, ?, ?)",
                params![id, i64::from(active), raw, now, now],
            ).db()?;
            Ok(())
        })?;
        self.invalidate_active_pool_ids();
        let mut result = serde_json::Map::new();
        result.insert("name".into(), Value::String(data.name.clone()));
        result.insert("proxyUrl".into(), Value::String(data.proxy_url.clone()));
        result.insert("noProxy".into(), Value::String(data.no_proxy.clone()));
        result.insert("type".into(), Value::String(data.r#type.clone()));
        result.insert("strictProxy".into(), Value::Bool(data.strict_proxy));
        result.insert(
            "lastTestedAt".into(),
            data.last_tested_at
                .clone()
                .map_or(Value::Null, Value::String),
        );
        result.insert(
            "lastError".into(),
            data.last_error.clone().map_or(Value::Null, Value::String),
        );
        result.insert("id".into(), Value::String(id));
        result.insert("isActive".into(), Value::Bool(active));
        result.insert("testStatus".into(), Value::String("unknown".into()));
        result.insert("createdAt".into(), Value::String(now.clone()));
        result.insert("updatedAt".into(), Value::String(now));
        Ok(result)
    }

    /// Insert pool payload and return its expanded row.
    pub fn insert_proxy_pool(&self, data: &Obj) -> Result<String> {
        let id = uuid::Uuid::new_v4().simple().to_string();
        let now = now_utc();
        let mut payload = data.clone();
        let active = payload
            .remove("isActive")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        let raw = serde_json::to_string(&payload)?;
        self.db().with(|c| { c.execute("INSERT INTO proxyPools (id,isActive,testStatus,data,createdAt,updatedAt) VALUES (?, ?, 'unknown', ?, ?, ?)",params![id,i64::from(active),raw,now,now]).db()?; Ok(()) })?;
        self.invalidate_active_pool_ids();
        Ok(id)
    }

    /// Update pool data and optional active state.
    pub fn update_proxy_pool(&self, id: &str, data: &Obj, is_active: Option<bool>) -> Result<()> {
        let raw = serde_json::to_string(data)?;
        self.db().with(|c| {
            if let Some(active) = is_active {
                c.execute(
                    "UPDATE proxyPools SET data=?,isActive=?,updatedAt=? WHERE id=?",
                    params![raw, i64::from(active), now_utc(), id],
                )
                .db()?;
            } else {
                c.execute(
                    "UPDATE proxyPools SET data=?,updatedAt=? WHERE id=?",
                    params![raw, now_utc(), id],
                )
                .db()?;
            }
            Ok(())
        })?;
        self.invalidate_active_pool_ids();
        Ok(())
    }

    /// Delete proxy pool.
    pub fn delete_proxy_pool(&self, id: &str) -> Result<()> {
        self.db().with(|c| {
            c.execute("DELETE FROM proxyPools WHERE id=?", [id]).db()?;
            Ok(())
        })?;
        self.invalidate_active_pool_ids();
        Ok(())
    }

    /// Update pool test outcome and latency metadata.
    pub fn set_proxy_pool_status(&self, id: &str, status: &str, latency_ms: i64) -> Result<()> {
        let now = now_utc();
        self.db().with(|c| {
            let raw: String = c
                .query_row("SELECT data FROM proxyPools WHERE id=?", [id], |r| r.get(0))
                .db()?;
            let mut data: Map<String, Value> = serde_json::from_str(&raw)?;
            data.insert("lastTestedAt".into(), Value::String(now.clone()));
            data.insert("latency".into(), Value::from(latency_ms));
            c.execute(
                "UPDATE proxyPools SET testStatus=?,data=?,updatedAt=? WHERE id=?",
                params![status, serde_json::to_string(&data)?, now, id],
            )
            .db()?;
            Ok(())
        })?;
        self.invalidate_active_pool_ids();
        Ok(())
    }

    /// Apply editable pool fields while keeping row-owned identity/timestamps outside JSON.
    pub fn update_proxy_pool_fields(&self, id: &str, updates: &Obj) -> Result<()> {
        self.db().with(|c| {
            let (raw, active, status): (String, i64, Option<String>) = c
                .query_row(
                    "SELECT data,isActive,testStatus FROM proxyPools WHERE id=?",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .db()?;
            let mut data: Obj = serde_json::from_str(&raw)?;
            let mut active = active != 0;
            let mut status = status.unwrap_or_default();
            for (key, value) in updates {
                match key.as_str() {
                    "id" | "createdAt" | "updatedAt" => (),
                    "isActive" => {
                        if let Some(value) = value.as_bool() {
                            active = value
                        }
                    }
                    "testStatus" => {
                        if let Some(value) = value.as_str() {
                            status = value.into()
                        }
                    }
                    _ => {
                        data.insert(key.clone(), value.clone());
                    }
                }
            }
            c.execute(
                "UPDATE proxyPools SET data=?,isActive=?,testStatus=?,updatedAt=? WHERE id=?",
                params![
                    serde_json::to_string(&data)?,
                    i64::from(active),
                    status,
                    now_utc(),
                    id
                ],
            )
            .db()?;
            Ok(())
        })?;
        self.invalidate_active_pool_ids();
        Ok(())
    }
}

/// Whether saved setting selects proxy-pool rotation.
pub fn is_proxy_pool_rotation(s: &str) -> bool {
    matches!(
        s.trim().to_ascii_lowercase().as_str(),
        "round-robin" | "roundrobin" | "random"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::fixtures;
    #[test]
    fn pool_update_and_test_status_preserve_dashboard_data() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let mut data = Obj::new();
        data.insert("name".into(), Value::String("pool".into()));
        data.insert("proxyUrl".into(), Value::String("http://one".into()));
        let id = repo.insert_proxy_pool(&data).expect("insert");
        let mut patch = Obj::new();
        patch.insert("name".into(), Value::String("renamed".into()));
        patch.insert("isActive".into(), Value::Bool(false));
        patch.insert("id".into(), Value::String("ignored".into()));
        repo.update_proxy_pool_fields(&id, &patch).expect("patch");
        assert!(
            repo.active_pool_ids()
                .expect("cache invalidated")
                .is_empty()
        );
        repo.set_proxy_pool_status(&id, "success", 23)
            .expect("status");
        let row = repo.get_proxy_pool(&id).expect("get").expect("pool");
        assert_eq!(row.name, "renamed");
        let raw: String = repo
            .db()
            .with(|c| {
                c.query_row("SELECT data FROM proxyPools WHERE id=?", [&id], |r| {
                    r.get(0)
                })
                .map_err(|e| crate::Error::Db(e.to_string()))
            })
            .expect("data");
        let stored: Value = serde_json::from_str(&raw).expect("JSON");
        assert_eq!(stored["latency"], 23);
    }

    #[test]
    fn test_insert_proxy_pool_respects_explicit_is_active_false() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let mut data = Obj::new();
        data.insert("name".into(), Value::String("off".into()));
        data.insert("proxyUrl".into(), Value::String("http://proxy".into()));
        data.insert("isActive".into(), Value::Bool(false));
        let id = repo.insert_proxy_pool(&data).expect("insert inactive pool");
        let raw: String = repo
            .db()
            .with(|conn| {
                conn.query_row("SELECT data FROM proxyPools WHERE id=?", [&id], |r| {
                    r.get(0)
                })
                .map_err(|e| crate::Error::Db(e.to_string()))
            })
            .expect("read payload");
        let payload: Value = serde_json::from_str(&raw).expect("decode payload");
        assert!(payload.get("isActive").is_none());
        assert!(repo.active_pool_ids().expect("candidate list").is_empty());
    }

    #[test]
    fn test_proxy_pool_is_edge_relay() {
        assert!(is_edge_relay_url("https://api.workers.dev/relay"));
        assert!(is_edge_relay_url(
            "https://host.example/.netlify/functions/relay"
        ));
        assert!(!is_edge_relay_url("https://notworkers.dev/relay"));
        assert!(is_proxy_pool_rotation("random"));
        assert!(!is_proxy_pool_rotation("sticky"));
    }
    #[test]
    fn test_insert_proxy_pool_data_shape() {
        let (_file, repo) = fixtures::repo().expect("schema fixture");
        let result = repo
            .insert_proxy_pool_data(&ProxyPoolData {
                name: "relay-x".into(),
                proxy_url: "https://relay.example".into(),
                no_proxy: "localhost".into(),
                r#type: "vercel".into(),
                strict_proxy: false,
                last_tested_at: None,
                last_error: None,
                is_active: Some(false),
            })
            .expect("insert");
        assert_eq!(result["isActive"], Value::Bool(false));
        assert_eq!(result["testStatus"], Value::String("unknown".into()));
        assert!(
            result["id"]
                .as_str()
                .is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
        );
        let (active, raw): (i64, String) = repo
            .db()
            .with(|conn| {
                conn.query_row(
                    "SELECT isActive,data FROM proxyPools WHERE id=?",
                    [&result["id"].as_str().expect("id")],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .map_err(|error| crate::Error::Db(error.to_string()))
            })
            .expect("read inserted row");
        assert_eq!(active, 0);
        assert_eq!(
            serde_json::from_str::<Value>(&raw).expect("JSON"),
            serde_json::json!({
                "name":"relay-x", "proxyUrl":"https://relay.example", "noProxy":"localhost", "type":"vercel", "strictProxy":false, "lastTestedAt":null, "lastError":null
            })
        );
    }

    #[test]
    fn proxy_pool_url_rotation_starts_at_second_member_and_edge_type_overrides_url() {
        let pool: ProxyPool = serde_json::from_value(
            serde_json::json!({"urls":["http://one","http://two"],"type":"http"}),
        )
        .expect("pool");
        assert_eq!(pool.next_url(), "http://two");
        assert_eq!(pool.next_url(), "http://one");
        let forced: ProxyPool = serde_json::from_value(
            serde_json::json!({"urls":["http://proxy"],"type":"cloudflare"}),
        )
        .expect("relay");
        assert!(forced.is_edge_relay());
        assert!(is_proxy_pool_rotation("round-robin"));
        assert!(!is_proxy_pool_rotation("sticky"));
    }

    #[test]
    fn test_active_pool_ids_drops_deactivated_and_deleted_pools() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        let mut data = Obj::new();
        data.insert("proxyUrl".into(), Value::String("http://proxy".into()));
        let id = repo.insert_proxy_pool(&data).expect("insert pool");
        assert_eq!(
            repo.active_pool_ids().expect("active ids").as_ref(),
            std::slice::from_ref(&id)
        );
        repo.update_proxy_pool_fields(
            &id,
            &serde_json::from_value(serde_json::json!({"isActive":false})).expect("patch"),
        )
        .expect("deactivate");
        assert!(repo.active_pool_ids().expect("inactive cache").is_empty());
        repo.update_proxy_pool_fields(
            &id,
            &serde_json::from_value(serde_json::json!({"isActive":true,"proxyUrl":""}))
                .expect("patch"),
        )
        .expect("clear URL");
        assert!(repo.active_pool_ids().expect("URL filter").is_empty());
        repo.update_proxy_pool_fields(
            &id,
            &serde_json::from_value(serde_json::json!({"proxyUrl":"http://proxy"})).expect("patch"),
        )
        .expect("restore URL");
        assert_eq!(
            repo.active_pool_ids().expect("active cache").as_ref(),
            std::slice::from_ref(&id)
        );
        repo.delete_proxy_pool(&id).expect("delete");
        assert!(repo.active_pool_ids().expect("deleted cache").is_empty());
    }

    #[test]
    fn test_get_proxy_pool_single_proxy_url_and_metadata() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        repo.db().with(|conn| {
            conn.execute("INSERT INTO proxyPools(id,data,isActive,testStatus,createdAt,updatedAt) VALUES('legacy','{\"name\":\"relay-pool\",\"proxyUrl\":\"https://relay.example.com\",\"type\":\"vercel\",\"noProxy\":\"localhost,*.internal\",\"strictProxy\":true}',1,NULL,'a','a')", [])
                .map_err(|error| crate::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed legacy row");
        let pool = repo
            .get_proxy_pool("legacy")
            .expect("read pool")
            .expect("pool exists");
        assert_eq!(pool.urls, ["https://relay.example.com"]);
        assert_eq!(pool.r#type, "vercel");
        assert_eq!(pool.no_proxy, "localhost,*.internal");
        assert!(pool.strict_proxy);
        assert_eq!(pool.next_url(), "https://relay.example.com");
    }

    #[test]
    fn test_active_pool_ids_are_scoped_to_their_repo() {
        let (_first_file, first) = fixtures::repo().expect("first DB");
        let (_second_file, second) = fixtures::repo().expect("second DB");
        let mut data = Obj::new();
        data.insert("proxyUrl".into(), Value::String("http://proxy".into()));
        let first_id = first.insert_proxy_pool(&data).expect("first pool");
        assert!(second.active_pool_ids().expect("second cache").is_empty());
        let second_id = second.insert_proxy_pool(&data).expect("second pool");
        assert_eq!(
            first.active_pool_ids().expect("first cache").as_ref(),
            [first_id]
        );
        assert_eq!(
            second.active_pool_ids().expect("second cache").as_ref(),
            [second_id]
        );
    }

    #[test]
    fn test_active_pool_ids_empty_when_all_inactive() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        let mut data = Obj::new();
        data.insert("proxyUrl".into(), Value::String("http://proxy".into()));
        let id = repo.insert_proxy_pool(&data).expect("insert pool");
        repo.update_proxy_pool_fields(
            &id,
            &serde_json::from_value(serde_json::json!({"isActive":false})).expect("patch"),
        )
        .expect("deactivate");
        assert!(repo.active_pool_ids().expect("active ids").is_empty());
    }

    #[test]
    fn test_list_proxy_pools_expands_payload_and_defaults_null_status() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        repo.db().with(|conn| {
            conn.execute("INSERT INTO proxyPools(id,data,isActive,testStatus,createdAt,updatedAt) VALUES('pool','{\"name\":\"relay\",\"proxyUrl\":\"http://proxy\",\"custom\":7}',1,NULL,'2025','2025')", [])
                .map_err(|error| crate::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed pool");
        let rows = repo.list_proxy_pool_rows().expect("list pools");
        assert_eq!(
            rows,
            [serde_json::from_value(serde_json::json!({
                "id":"pool", "name":"relay", "proxyUrl":"http://proxy", "custom":7,
                "isActive":true, "testStatus":"", "createdAt":"2025", "updatedAt":"2025"
            }))
            .expect("row payload")]
        );
    }

    #[test]
    fn list_proxy_pools_null_status_and_newest_first() {
        let (_file, repo) = fixtures::repo().expect("fixture DB");
        repo.db().with(|conn| {
            conn.execute("INSERT INTO proxyPools(id,data,isActive,testStatus,createdAt,updatedAt) VALUES('older','{}',1,NULL,'2024-01-01','2024-01-01'),('newer','{}',0,'ok','2025-01-01','2025-01-01')", [])
                .map_err(|error| crate::Error::Db(error.to_string()))?;
            Ok(())
        }).expect("seed rows");
        let rows = repo.list_proxy_pool_rows().expect("list rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0]["id"], "newer");
        assert_eq!(rows[1]["id"], "older");
        assert_eq!(rows[1]["testStatus"], "");
        assert_eq!(rows[1]["isActive"], Value::Bool(true));
    }

    #[test]
    fn test_active_pool_ids_skip_pools_without_url() {
        let (_file, repo) = fixtures::repo().expect("fixture database");
        let empty = repo.insert_proxy_pool(&Obj::new()).expect("empty pool");
        let mut payload = Obj::new();
        payload.insert("proxyUrl".into(), Value::String("http://usable".into()));
        let usable = repo.insert_proxy_pool(&payload).expect("usable pool");
        assert_eq!(
            repo.active_pool_ids().expect("candidates").as_ref(),
            std::slice::from_ref(&usable)
        );
        assert_ne!(empty, usable);
    }
}
