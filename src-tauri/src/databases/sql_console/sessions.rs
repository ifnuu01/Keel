use super::SqlTabSession;
use crate::databases::libsql_http::LibsqlClient;
use crate::databases::schema_crud::ActiveDbPool;
use sqlx::pool::PoolConnection;
use sqlx::{MySql, MySqlPool, PgPool, Postgres, Sqlite};
use std::collections::HashMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

const CANCEL_RPC_TIMEOUT_SECS: u64 = 3;

/// Dedicated connection pinned to a single SQL Console tab so session state
/// (`BEGIN ... COMMIT`, `SET search_path`, `CREATE TEMP TABLE`) persists across runs.
pub(super) enum TabConnection {
    Postgres {
        conn: PoolConnection<Postgres>,
        backend_pid: Option<i32>,
    },
    Mysql {
        conn: PoolConnection<MySql>,
        connection_id: Option<u64>,
    },
    Sqlite {
        conn: PoolConnection<Sqlite>,
    },
    Libsql {
        client: LibsqlClient,
    },
}

pub(super) struct PinnedTabConnection {
    pub conn_id: String,
    pub db_name: Option<String>,
    pub conn: TabConnection,
}

#[derive(Clone)]
pub(super) enum CancelTarget {
    Postgres {
        pool: PgPool,
        backend_pid: Option<i32>,
    },
    Mysql {
        pool: MySqlPool,
        connection_id: Option<u64>,
    },
    Sqlite,
    Libsql,
    Mongodb,
    Redis,
}

#[derive(Clone)]
pub(super) struct ActiveCancelHandle {
    pub cancel_token: CancellationToken,
    pub target: CancelTarget,
}

/// Guarantees strict tab isolation: switching databases via `USE <db>` or `\c <db>`
/// updates only the calling `tab_id` entry and never mutates sibling tabs.
///
/// Also owns per-tab pinned connections (take-use-return, never holding locks across `.await`)
/// and active cancellation handles.
#[derive(Default)]
pub struct SqlSessionRegistry {
    sessions: RwLock<HashMap<String, SqlTabSession>>,
    db_pools: RwLock<HashMap<(String, String), Arc<ActiveDbPool>>>,
    tab_connections: RwLock<HashMap<String, PinnedTabConnection>>,
    active_cancels: StdMutex<HashMap<String, ActiveCancelHandle>>,
}

impl SqlSessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn get_session(&self, tab_id: &str) -> Option<SqlTabSession> {
        self.sessions.read().await.get(tab_id).cloned()
    }

    pub async fn upsert_session(
        &self,
        tab_id: &str,
        conn_id: &str,
        db_name: Option<String>,
    ) -> SqlTabSession {
        let normalized_db = normalize_optional_db(db_name);
        let session = SqlTabSession {
            tab_id: tab_id.to_string(),
            conn_id: conn_id.to_string(),
            db_name: normalized_db,
        };
        let mut sessions = self.sessions.write().await;
        let changed = sessions
            .get(tab_id)
            .is_some_and(|prev| prev.conn_id != session.conn_id || prev.db_name != session.db_name);
        sessions.insert(tab_id.to_string(), session.clone());
        drop(sessions);

        if changed {
            let stale = self.tab_connections.write().await.remove(tab_id);
            drop(stale);
        }
        session
    }

    pub async fn set_tab_database(
        &self,
        tab_id: &str,
        conn_id: &str,
        db_name: Option<String>,
    ) -> SqlTabSession {
        self.upsert_session(tab_id, conn_id, db_name).await
    }

    pub async fn close_tab(&self, tab_id: &str) {
        self.sessions.write().await.remove(tab_id);
        let pinned = self.tab_connections.write().await.remove(tab_id);
        drop(pinned);
        let _ = self.cancel_tab_query(tab_id).await;
    }

    /// Cancels an active query in `tab_id` if one is running.
    ///
    /// Returns `true` if an active query handle was found and signalled, `false` if already idle.
    pub async fn cancel_tab_query(&self, tab_id: &str) -> bool {
        let handle = self
            .active_cancels
            .lock()
            .ok()
            .and_then(|guard| guard.get(tab_id).cloned());
        let Some(handle) = handle else {
            return false;
        };
        handle.cancel_token.cancel();
        send_server_side_cancel(&handle.target).await;
        true
    }

    /// Cancels all active SQL console query tokens synchronously (used on app shutdown).
    pub fn cancel_all(&self) {
        let handles: Vec<ActiveCancelHandle> = self
            .active_cancels
            .lock()
            .ok()
            .map_or_default(|mut guard| guard.drain().map(|(_, handle)| handle).collect());
        for handle in handles {
            handle.cancel_token.cancel();
        }
    }

    pub(super) async fn take_tab_connection(&self, tab_id: &str) -> Option<PinnedTabConnection> {
        self.tab_connections.write().await.remove(tab_id)
    }

    pub(super) async fn return_tab_connection(&self, tab_id: &str, pinned: PinnedTabConnection) {
        let still_valid = self
            .sessions
            .read()
            .await
            .get(tab_id)
            .is_some_and(|s| s.conn_id == pinned.conn_id && s.db_name == pinned.db_name);
        if still_valid {
            self.tab_connections
                .write()
                .await
                .insert(tab_id.to_string(), pinned);
        } else {
            drop(pinned);
        }
    }

    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async signature for existing .await callers while using std::sync::Mutex for synchronous shutdown cancellation"
    )]
    pub(super) async fn register_cancel(&self, tab_id: &str, handle: ActiveCancelHandle) {
        if let Ok(mut guard) = self.active_cancels.lock() {
            guard.insert(tab_id.to_string(), handle);
        }
    }

    #[allow(
        clippy::unused_async,
        clippy::unused_async_trait_impl,
        reason = "preserves async signature for existing .await callers while using std::sync::Mutex for synchronous shutdown cancellation"
    )]
    pub(super) async fn clear_cancel(&self, tab_id: &str) {
        if let Ok(mut guard) = self.active_cancels.lock() {
            guard.remove(tab_id);
        }
    }

    pub async fn clear_connection_pools(&self, connection_id: &str) {
        // Identify tabs belonging to this connection so their queries can be cancelled
        let tab_ids: Vec<String> = {
            let sessions = self.sessions.read().await;
            sessions
                .iter()
                .filter(|(_, s)| s.conn_id == connection_id)
                .map(|(id, _)| id.clone())
                .collect()
        };

        for tab_id in &tab_ids {
            let _ = self.cancel_tab_query(tab_id).await;
        }

        // Drop all pinned connections for this connection_id before closing pools
        let dropped_conns: Vec<PinnedTabConnection> = {
            let mut conns = self.tab_connections.write().await;
            let keys: Vec<String> = conns
                .iter()
                .filter(|(_, p)| p.conn_id == connection_id)
                .map(|(k, _)| k.clone())
                .collect();
            let mut out = Vec::with_capacity(keys.len());
            for key in keys {
                if let Some(p) = conns.remove(&key) {
                    out.push(p);
                }
            }
            out
        };
        drop(dropped_conns);

        let removed: Vec<Arc<ActiveDbPool>> = {
            let mut pools = self.db_pools.write().await;
            let keys_to_remove: Vec<(String, String)> = pools
                .keys()
                .filter(|(cid, _)| cid == connection_id)
                .cloned()
                .collect();
            let mut out = Vec::with_capacity(keys_to_remove.len());
            for key in keys_to_remove {
                if let Some(pool) = pools.remove(&key) {
                    out.push(pool);
                }
            }
            out
        };

        for arc_pool in removed {
            if let Ok(pool) = Arc::try_unwrap(arc_pool) {
                pool.close().await;
            }
        }
    }

    pub(super) async fn get_cached_pool(
        &self,
        conn_id: &str,
        db_name: &str,
    ) -> Option<Arc<ActiveDbPool>> {
        self.db_pools
            .read()
            .await
            .get(&(conn_id.to_string(), db_name.to_string()))
            .cloned()
    }

    pub(super) async fn cache_pool(&self, conn_id: &str, db_name: &str, pool: Arc<ActiveDbPool>) {
        self.db_pools
            .write()
            .await
            .insert((conn_id.to_string(), db_name.to_string()), pool);
    }
}

pub(super) async fn send_server_side_cancel(target: &CancelTarget) {
    let timeout = Duration::from_secs(CANCEL_RPC_TIMEOUT_SECS);
    match target {
        CancelTarget::Postgres {
            pool,
            backend_pid: Some(pid),
        } => {
            let _ = tokio::time::timeout(
                timeout,
                sqlx::query("SELECT pg_cancel_backend($1)")
                    .bind(*pid)
                    .execute(pool),
            )
            .await;
        }
        CancelTarget::Mysql {
            pool,
            connection_id: Some(conn_id),
        } => {
            // `conn_id` is a `u64` retrieved from `SELECT CONNECTION_ID()`, never user input.
            let kill_sql = format!("KILL QUERY {conn_id}");
            let _ = tokio::time::timeout(timeout, sqlx::query(&kill_sql).execute(pool)).await;
        }
        CancelTarget::Postgres {
            backend_pid: None, ..
        }
        | CancelTarget::Mysql {
            connection_id: None,
            ..
        }
        | CancelTarget::Sqlite
        | CancelTarget::Libsql
        | CancelTarget::Mongodb
        | CancelTarget::Redis => {}
    }
}

pub(super) fn normalize_optional_db(db_name: Option<String>) -> Option<String> {
    db_name.and_then(|s| {
        let trimmed = s.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancel_all_aborts_all_active_query_tokens_synchronously() {
        let registry = SqlSessionRegistry::new();
        let t1 = CancellationToken::new();
        let t2 = CancellationToken::new();
        registry
            .register_cancel(
                "tab-1",
                ActiveCancelHandle {
                    cancel_token: t1.clone(),
                    target: CancelTarget::Sqlite,
                },
            )
            .await;
        registry
            .register_cancel(
                "tab-2",
                ActiveCancelHandle {
                    cancel_token: t2.clone(),
                    target: CancelTarget::Redis,
                },
            )
            .await;

        registry.cancel_all();

        assert!(t1.is_cancelled());
        assert!(t2.is_cancelled());
        assert!(!registry.cancel_tab_query("tab-1").await);
    }
}
