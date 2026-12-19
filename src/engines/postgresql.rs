//! PostgreSQL engine, ported from searx/engines/postgresql.py.
//!
//! An offline engine: it runs the configured SELECT statement against a
//! PostgreSQL database and returns the rows as key/value results.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock, mpsc};
use std::time::Duration;

use futures::TryStreamExt;
use tokio::sync::Semaphore;
use tokio_postgres::types::{FromSql, ToSql, Type};

use crate::engine::util::ResultBuilder;
use crate::engine::{
    Engine, EngineDefaults, EngineError, EngineItem, EngineMeta, EngineRequest, EngineResponse,
};
use crate::query::Query;
use crate::results::Template;
use crate::settings::EngineConfig;

// engine-id: postgresql

const DEFAULTS: EngineDefaults = EngineDefaults {
    categories: &["general"],
    shortcut: "",
    paging: true,
    time_range_support: false,
    safesearch: false,
    language_support: false,
    weight: 1.0,
    timeout: 5.0,
};

const MAX_ROWS: usize = 1_000;
const MAX_RESULT_BYTES: usize = 8 * 1024 * 1024;

pub(super) fn async_db_runtime() -> Result<&'static tokio::runtime::Runtime, EngineError> {
    static RUNTIME: OnceLock<Result<tokio::runtime::Runtime, std::io::Error>> = OnceLock::new();
    RUNTIME
        .get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .max_blocking_threads(8)
                .enable_all()
                .build()
        })
        .as_ref()
        .map_err(|error| EngineError::Message(format!("database runtime: {error}")))
}

/// A PostgreSQL connection description.
pub struct Postgresql {
    meta: EngineMeta,
    permits: Arc<Semaphore>,
    host: String,
    port: u16,
    database: String,
    username: String,
    password: String,
    query_str: String,
    limit: i64,
}

impl Postgresql {
    pub fn from_config(config: &EngineConfig) -> Result<Arc<Self>, String> {
        let meta = EngineMeta::from_config(config, DEFAULTS);
        let query_str = meta.opt_str("query_str").unwrap_or("").trim().to_string();
        if query_str.is_empty() {
            return Err("postgresql requires the query_str option".into());
        }
        if !query_str.to_lowercase().starts_with("select ") {
            return Err("postgresql only supports SELECT statements".into());
        }
        let host = meta.opt_str("host").unwrap_or("127.0.0.1").to_string();
        let port = meta
            .opt_i64("port")
            .and_then(|value| u16::try_from(value).ok())
            .unwrap_or(5432);
        let database = meta.opt_str("database").unwrap_or("").to_string();
        let username = meta.opt_str("username").unwrap_or("").to_string();
        let password = meta.opt_str("password").unwrap_or("").to_string();
        let limit = meta
            .opt_i64("limit")
            .unwrap_or(10)
            .clamp(1, MAX_ROWS as i64);
        Ok(Arc::new(Self {
            meta,
            permits: Arc::new(Semaphore::new(4)),
            host,
            port,
            database,
            username,
            password,
            query_str,
            limit,
        }))
    }

    fn timeout(&self) -> Duration {
        self.meta.timeout.max(Duration::from_millis(100))
    }

    fn config(&self) -> tokio_postgres::Config {
        let timeout = self.timeout();
        let milliseconds = timeout.as_millis().max(1).min(u128::from(i32::MAX as u32));
        let keepalive =
            Duration::from_secs(timeout.as_secs() + u64::from(timeout.subsec_nanos() > 0));
        let options = format!("-c statement_timeout={milliseconds} -c lock_timeout={milliseconds}");
        let mut config = tokio_postgres::Config::new();
        config
            .host(&self.host)
            .port(self.port)
            .dbname(&self.database)
            .user(&self.username)
            .password(self.password.clone())
            .connect_timeout(timeout)
            .tcp_user_timeout(timeout)
            // Whole seconds only: a sub-second value makes setsockopt fail with EINVAL.
            .keepalives_idle(keepalive)
            .keepalives_interval(keepalive)
            .keepalives_retries(1)
            .options(&options);
        config
    }
}

impl Engine for Postgresql {
    fn meta(&self) -> &EngineMeta {
        &self.meta
    }

    fn build_request(&self, _query: &Query, _pageno: u32) -> Result<EngineRequest, EngineError> {
        Err(EngineError::Message(
            "postgresql is an offline engine".into(),
        ))
    }

    fn parse(
        &self,
        _response: &EngineResponse,
        _query: &Query,
    ) -> Result<Vec<EngineItem>, EngineError> {
        Ok(Vec::new())
    }

    fn is_offline(&self) -> bool {
        true
    }

    fn search_offline(&self, query: &Query, pageno: u32) -> Result<Vec<EngineItem>, EngineError> {
        let offset = i64::from(pageno.saturating_sub(1)) * self.limit;
        let statement = format!("{} LIMIT {} OFFSET {}", self.query_str, self.limit, offset);
        let permit =
            self.permits.clone().try_acquire_owned().map_err(|_| {
                EngineError::Message("postgresql: too many concurrent queries".into())
            })?;
        let config = self.config();
        let text = query.query_text();
        let timeout = self.timeout();
        let deadline = tokio::time::Instant::now() + timeout;
        let (send, receive) = mpsc::sync_channel(1);
        async_db_runtime()?.spawn(async move {
            let rows =
                tokio::time::timeout_at(deadline, run_query(&config, &statement, &text, deadline))
                    .await
                    .unwrap_or_else(|_| Err(query_timeout()));
            drop(permit);
            let _ = send.send(rows);
        });
        let rows = receive.recv().map_err(|error| {
            EngineError::Message(format!("postgresql: query worker stopped: {error}"))
        })??;
        Ok(rows
            .into_iter()
            .enumerate()
            .map(|(index, row)| row_to_item(index, row))
            .collect())
    }
}

fn query_timeout() -> EngineError {
    EngineError::Message("postgresql: query timed out".into())
}

async fn run_query(
    config: &tokio_postgres::Config,
    statement: &str,
    text: &str,
    deadline: tokio::time::Instant,
) -> Result<Vec<BTreeMap<String, String>>, EngineError> {
    let (client, connection) = config
        .connect(tokio_postgres::NoTls)
        .await
        .map_err(|error| EngineError::Message(format!("postgresql: cannot connect: {error}")))?;
    // Keep the socket in the deadline-bound future so dropping it closes the connection.
    tokio::select! {
        biased;
        rows = read_rows(&client, statement, text, deadline) => rows,
        outcome = connection => Err(EngineError::Message(match outcome {
            Ok(()) => "postgresql: connection closed before the query finished".into(),
            Err(error) => format!("postgresql: connection failed: {error}"),
        })),
    }
}

async fn read_rows(
    client: &tokio_postgres::Client,
    statement: &str,
    text: &str,
    deadline: tokio::time::Instant,
) -> Result<Vec<BTreeMap<String, String>>, EngineError> {
    let params: [&(dyn ToSql + Sync); 1] = [&text];
    let stream = client
        .query_raw(statement, params)
        .await
        .map_err(|error| EngineError::Message(format!("postgresql: query failed: {error}")))?;
    let mut stream = std::pin::pin!(stream);
    let mut rows = Vec::new();
    let mut bytes = 0usize;
    while rows.len() < MAX_ROWS {
        if tokio::time::Instant::now() >= deadline {
            return Err(query_timeout());
        }
        let Some(row) = stream
            .try_next()
            .await
            .map_err(|error| EngineError::Message(format!("postgresql: row failed: {error}")))?
        else {
            break;
        };
        let mut fields = BTreeMap::new();
        for (index, column) in row.columns().iter().enumerate() {
            let value: Option<ScalarText> = row.try_get(index).map_err(|error| {
                EngineError::Message(format!(
                    "postgresql: cannot decode column {} ({}): {error}",
                    column.name(),
                    column.type_(),
                ))
            })?;
            if let Some(value) = value {
                bytes += column.name().len() + value.text.len().max(value.wire_bytes);
                if bytes > MAX_RESULT_BYTES {
                    return Err(EngineError::Message(
                        "postgresql: result byte limit exceeded".into(),
                    ));
                }
                fields.insert(column.name().to_string(), value.text);
            }
        }
        rows.push(fields);
    }
    if tokio::time::Instant::now() >= deadline {
        return Err(query_timeout());
    }
    Ok(rows)
}

#[derive(Debug)]
struct ScalarText {
    text: String,
    wire_bytes: usize,
}

impl<'a> FromSql<'a> for ScalarText {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        if raw.len() > MAX_RESULT_BYTES {
            return Err("result byte limit exceeded".into());
        }
        let text = match *ty {
            Type::INT2 => i16::from_sql(ty, raw)?.to_string(),
            Type::INT4 => i32::from_sql(ty, raw)?.to_string(),
            Type::INT8 => i64::from_sql(ty, raw)?.to_string(),
            Type::OID => u32::from_sql(ty, raw)?.to_string(),
            Type::FLOAT4 => f32::from_sql(ty, raw)?.to_string(),
            Type::FLOAT8 => f64::from_sql(ty, raw)?.to_string(),
            Type::BOOL => bool::from_sql(ty, raw)?.to_string(),
            Type::BYTEA => format!("<{} bytes>", raw.len()),
            Type::UUID => {
                let bytes: [u8; 16] = raw.try_into()?;
                let hex = crate::engine::util::hex_encode(&bytes);
                format!(
                    "{}-{}-{}-{}-{}",
                    &hex[..8],
                    &hex[8..12],
                    &hex[12..16],
                    &hex[16..20],
                    &hex[20..]
                )
            }
            Type::JSONB => match raw {
                [1, json @ ..] => std::str::from_utf8(json)?.to_owned(),
                _ => return Err("unsupported JSONB encoding".into()),
            },
            Type::JSON => std::str::from_utf8(raw)?.to_owned(),
            _ => match ty.kind() {
                tokio_postgres::types::Kind::Domain(base) => return Self::from_sql(base, raw),
                tokio_postgres::types::Kind::Enum(_) => std::str::from_utf8(raw)?.to_owned(),
                _ if <&str as FromSql>::accepts(ty) => <&str>::from_sql(ty, raw)?.to_owned(),
                _ => return Err(format!("unsupported PostgreSQL type {ty}").into()),
            },
        };
        Ok(Self {
            text,
            wire_bytes: raw.len(),
        })
    }

    fn accepts(_: &Type) -> bool {
        true
    }
}

/// One row as a key/value result (upstream KeyValue result type).
pub(crate) fn row_to_item(index: usize, row: BTreeMap<String, String>) -> EngineItem {
    let title = ["title", "name", "label", "valkey_key"]
        .iter()
        .find_map(|key| row.get(*key).filter(|value| !value.is_empty()).cloned())
        .or_else(|| row.values().find(|value| !value.is_empty()).cloned())
        .unwrap_or_else(|| format!("row {}", index + 1));
    let mut builder =
        ResultBuilder::new(format!("keyvalue:{index}"), title).template(Template::KeyValue);
    for (key, value) in &row {
        builder = builder.metadata(key, value);
    }
    builder.build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_postgres_scalars_and_distinguishes_null_from_errors() {
        for (ty, bytes, expected) in [
            (Type::TEXT, b"hello".to_vec(), "hello"),
            (Type::VARCHAR, b"varchar".to_vec(), "varchar"),
            (Type::NAME, b"name".to_vec(), "name"),
            (Type::INT2, (-2i16).to_be_bytes().to_vec(), "-2"),
            (Type::INT4, 42i32.to_be_bytes().to_vec(), "42"),
            (
                Type::INT8,
                i64::MAX.to_be_bytes().to_vec(),
                "9223372036854775807",
            ),
            (Type::FLOAT4, 1.5f32.to_be_bytes().to_vec(), "1.5"),
            (Type::FLOAT8, 2.25f64.to_be_bytes().to_vec(), "2.25"),
            (Type::BOOL, vec![1], "true"),
            (Type::JSON, br#"{"value":1}"#.to_vec(), r#"{"value":1}"#),
            (Type::JSONB, b"\x01[1,true]".to_vec(), "[1,true]"),
            (
                Type::UUID,
                vec![0xab; 16],
                "abababab-abab-abab-abab-abababababab",
            ),
        ] {
            assert_eq!(ScalarText::from_sql(&ty, &bytes).unwrap().text, expected);
        }
        assert!(
            Option::<ScalarText>::from_sql_null(&Type::INT4)
                .unwrap()
                .is_none()
        );
        assert!(ScalarText::from_sql(&Type::TEXT, &[0xff]).is_err());
        assert!(ScalarText::from_sql(&Type::INT4, &[0]).is_err());
        assert!(ScalarText::from_sql(&Type::JSONB, &[2, b'0']).is_err());
        assert!(ScalarText::from_sql(&Type::TEXT, &vec![b'a'; MAX_RESULT_BYTES + 1]).is_err());
    }

    fn config() -> EngineConfig {
        let mut config = EngineConfig::new("postgresql", "postgresql", "", &["general"]);
        config.extra.insert(
            "query_str".into(),
            toml::Value::String("SELECT * FROM docs WHERE body = $1".to_string()),
        );
        config
            .extra
            .insert("database".into(), toml::Value::String("searx".into()));
        config
    }

    #[test]
    fn requires_a_select_statement() {
        let bare = EngineConfig::new("postgresql", "postgresql", "", &["general"]);
        assert!(Postgresql::from_config(&bare).is_err());
        let mut update = bare;
        update.extra.insert(
            "query_str".into(),
            toml::Value::String("UPDATE docs SET body = 1".into()),
        );
        assert!(Postgresql::from_config(&update).is_err());
    }

    #[test]
    fn reads_the_connection_settings() {
        let engine = Postgresql::from_config(&config()).expect("engine");
        assert_eq!(engine.host, "127.0.0.1");
        assert_eq!(engine.port, 5432);
        assert_eq!(engine.limit, 10);
        assert_eq!(engine.config().get_dbname(), Some("searx"));
        assert_eq!(engine.permits.available_permits(), 4);
        assert!(engine.is_offline());
    }

    fn settings_for(port: u16, timeout: f64) -> EngineConfig {
        let mut settings = config();
        settings.timeout = Some(timeout);
        settings
            .extra
            .insert("port".into(), toml::Value::Integer(i64::from(port)));
        settings
    }

    /// A local listener that either holds accepted sockets open and silent or
    /// closes them at once; the thread stops and is joined on drop.
    struct Peer {
        port: u16,
        stop: Arc<std::sync::atomic::AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl Peer {
        fn start(hold: bool) -> Self {
            use std::sync::atomic::Ordering;
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.set_nonblocking(true).unwrap();
            let port = listener.local_addr().unwrap().port();
            let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let flag = stop.clone();
            let handle = std::thread::spawn(move || {
                let mut held = Vec::new();
                while !flag.load(Ordering::Relaxed) {
                    match listener.accept() {
                        Ok((stream, _)) if hold => held.push(stream),
                        Ok(_) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
            });
            Self {
                port,
                stop,
                handle: Some(handle),
            }
        }
    }

    impl Drop for Peer {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            if let Some(handle) = self.handle.take() {
                let _ = handle.join();
            }
        }
    }

    #[test]
    fn sub_second_timeouts_keep_whole_second_keepalives() {
        let engine = Postgresql::from_config(&settings_for(1, 0.2)).expect("engine");
        let config = engine.config();
        assert_eq!(config.get_keepalives_idle(), Duration::from_secs(1));
        assert_eq!(
            config.get_keepalives_interval(),
            Some(Duration::from_secs(1))
        );
        // The socket options are applied on connect: refusal must not be EINVAL.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let peer = Peer::start(false);
        let engine = Postgresql::from_config(&settings_for(peer.port, 0.2)).expect("engine");
        let error = runtime
            .block_on(engine.config().connect(tokio_postgres::NoTls))
            .err()
            .expect("a closed peer never completes the handshake");
        assert!(
            !format!("{error:?}").contains("Invalid argument"),
            "{error:?}"
        );
    }

    #[test]
    fn silent_peers_time_out_and_release_every_permit() {
        let peer = Peer::start(true);
        let engine = Postgresql::from_config(&settings_for(peer.port, 0.3)).expect("engine");
        let query = Query::parse("rust", &crate::engine::EngineRegistry::default(), &[]);
        // More attempts than permits: a leaked permit would turn the last into
        // "too many concurrent queries".
        for _ in 0..6 {
            let started = std::time::Instant::now();
            let error = match engine.search_offline(&query, 1) {
                Err(EngineError::Message(message)) => message,
                other => panic!("expected an error, got {other:?}"),
            };
            assert_eq!(error, "postgresql: query timed out");
            assert!(started.elapsed() < Duration::from_secs(2));
            assert_eq!(engine.permits.available_permits(), 4);
        }
    }

    #[test]
    fn rows_become_keyvalue_results() {
        let mut row = BTreeMap::new();
        row.insert("title".to_string(), "Doc".to_string());
        row.insert("url".to_string(), "https://example.test".to_string());
        let item = row_to_item(0, row);
        match item {
            EngineItem::Result(result) => {
                assert_eq!(result.title, "Doc");
                assert_eq!(result.template, Template::KeyValue);
                assert_eq!(
                    result.metadata.get("url").map(String::as_str),
                    Some("https://example.test")
                );
            }
            _ => panic!("expected a result"),
        }
    }
}
