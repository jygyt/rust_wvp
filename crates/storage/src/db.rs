//! Dual-engine SQLite + PostgreSQL runtime pool, transaction wrapper,
//! row decoder, and SQLite-to-PostgreSQL SQL dialect translator.
//!
//! Keeps `wvp-server` free of SQLite-only `sqlx::SqlitePool` coupling so the
//! entire control plane can run natively against either SQLite (`sqlite://...`)
//! or PostgreSQL (`postgres://...` / `postgresql://...`) with zero silent fallback.

use sqlx::{
    PgPool, Row, SqlitePool,
    postgres::{PgPoolOptions, PgRow},
    sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
    },
};
use std::{str::FromStr, time::Duration};

pub const PG_UTC_NOW_SQL: &str =
    "to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')";

/// Format a UNIX epoch timestamp (seconds) as UTC `YYYY-MM-DD HH:MM:SS` matching
/// SQLite `CURRENT_TIMESTAMP` and PostgreSQL `PG_UTC_NOW_SQL`.
pub fn format_utc_datetime(epoch_secs: i64) -> String {
    let days = epoch_secs.div_euclid(86_400);
    let secs_of_day = epoch_secs.rem_euclid(86_400);
    let h = secs_of_day / 3600;
    let m = (secs_of_day % 3600) / 60;
    let s = secs_of_day % 60;
    // Howard Hinnant's civil_from_days algorithm (accurate for all Gregorian dates)
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let mo = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + i64::from(mo <= 2);
    format!("{yr:04}-{mo:02}-{d:02} {h:02}:{m:02}:{s:02}")
}

#[derive(Clone, Debug)]
pub enum DbPool {
    Sqlite(SqlitePool),
    Postgres(PgPool),
}

impl From<SqlitePool> for DbPool {
    fn from(pool: SqlitePool) -> Self {
        Self::Sqlite(pool)
    }
}

impl From<PgPool> for DbPool {
    fn from(pool: PgPool) -> Self {
        Self::Postgres(pool)
    }
}

impl DbPool {
    pub async fn connect(url: &str) -> Result<Self, sqlx::Error> {
        let lower = url.trim().to_ascii_lowercase();
        if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
            Self::connect_postgres(url, Duration::from_secs(5)).await
        } else if lower.starts_with("sqlite:") {
            let is_memory = lower == "sqlite::memory:" || lower.contains("mode=memory");
            let is_read_only = lower.contains("mode=ro");
            let mut opts = SqliteConnectOptions::from_str(url)?
                .foreign_keys(true)
                .busy_timeout(Duration::from_secs(5))
                .synchronous(SqliteSynchronous::Normal);
            if !is_read_only {
                opts = if is_memory {
                    opts.journal_mode(SqliteJournalMode::Memory)
                } else {
                    opts.journal_mode(SqliteJournalMode::Wal)
                };
            }
            let pool = SqlitePoolOptions::new()
                .max_connections(if is_memory { 1 } else { 16 })
                .acquire_timeout(Duration::from_secs(5))
                .connect_with(opts)
                .await?;
            Ok(Self::Sqlite(pool))
        } else {
            Err(sqlx::Error::Configuration(
                "Unsupported database URL scheme".into(),
            ))
        }
    }

    pub async fn connect_sqlite_memory() -> Result<Self, sqlx::Error> {
        let opts = SqliteConnectOptions::from_str("sqlite::memory:")?
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5))
            .journal_mode(SqliteJournalMode::Memory);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(opts)
            .await?;
        Ok(Self::Sqlite(pool))
    }

    pub async fn purge_expired_sessions(&self) -> Result<u64, sqlx::Error> {
        match self {
            Self::Sqlite(p) => crate::Store(p.clone()).purge_expired().await,
            Self::Postgres(p) => crate::PgStore(p.clone()).purge_expired().await,
        }
    }

    pub async fn connect_postgres(url: &str, timeout: Duration) -> Result<Self, sqlx::Error> {
        let pool = PgPoolOptions::new()
            .max_connections(16)
            .acquire_timeout(timeout)
            .connect(url)
            .await?;
        let _: i64 = sqlx::query_scalar("SELECT 1::BIGINT")
            .fetch_one(&pool)
            .await?;
        Ok(Self::Postgres(pool))
    }

    pub async fn init_schema(&self) -> Result<(), sqlx::Error> {
        match self {
            Self::Sqlite(p) => crate::init_sqlite_schema(p).await,
            Self::Postgres(p) => crate::init_postgres_schema(p).await,
        }
    }

    pub fn dialect_name(&self) -> &'static str {
        match self {
            Self::Sqlite(_) => "sqlite",
            Self::Postgres(_) => "postgres",
        }
    }

    pub fn is_postgres(&self) -> bool {
        matches!(self, Self::Postgres(_))
    }

    pub fn as_sqlite(&self) -> Option<&SqlitePool> {
        match self {
            Self::Sqlite(p) => Some(p),
            Self::Postgres(_) => None,
        }
    }

    pub fn as_postgres(&self) -> Option<&PgPool> {
        match self {
            Self::Postgres(p) => Some(p),
            Self::Sqlite(_) => None,
        }
    }

    pub async fn begin(&self) -> Result<DbTx<'_>, sqlx::Error> {
        match self {
            Self::Sqlite(p) => Ok(DbTx::Sqlite(p.begin().await?)),
            Self::Postgres(p) => Ok(DbTx::Postgres(p.begin().await?)),
        }
    }

    pub async fn begin_immediate(&self) -> Result<DbTx<'_>, sqlx::Error> {
        match self {
            Self::Sqlite(p) => Ok(DbTx::Sqlite(p.begin_with("BEGIN IMMEDIATE").await?)),
            Self::Postgres(p) => Ok(DbTx::Postgres(p.begin().await?)),
        }
    }

    pub async fn execute_raw(&self, sql: &str) -> Result<(), sqlx::Error> {
        match self {
            Self::Sqlite(p) => {
                sqlx::raw_sql(sql).execute(p).await?;
                Ok(())
            }
            Self::Postgres(p) => {
                sqlx::raw_sql(sql).execute(p).await?;
                Ok(())
            }
        }
    }

    pub async fn close(&self) {
        match self {
            Self::Sqlite(p) => p.close().await,
            Self::Postgres(p) => p.close().await,
        }
    }
}

pub enum DbTx<'a> {
    Sqlite(sqlx::Transaction<'a, sqlx::Sqlite>),
    Postgres(sqlx::Transaction<'a, sqlx::Postgres>),
}

impl<'a> DbTx<'a> {
    pub async fn commit(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Sqlite(tx) => tx.commit().await,
            Self::Postgres(tx) => tx.commit().await,
        }
    }

    pub async fn rollback(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Sqlite(tx) => tx.rollback().await,
            Self::Postgres(tx) => tx.rollback().await,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct DbQueryResult {
    rows_affected: u64,
}

impl DbQueryResult {
    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }
}

pub enum DbRow {
    Sqlite(SqliteRow),
    Postgres(PgRow),
}

pub trait DbColIndex: Copy {
    fn get_sqlite<T: FromDbCell>(self, row: &SqliteRow) -> Result<T, sqlx::Error>;
    fn get_pg<T: FromDbCell>(self, row: &PgRow) -> Result<T, sqlx::Error>;
}

impl DbColIndex for &str {
    fn get_sqlite<T: FromDbCell>(self, row: &SqliteRow) -> Result<T, sqlx::Error> {
        T::get_sqlite_by_name(row, self)
    }
    fn get_pg<T: FromDbCell>(self, row: &PgRow) -> Result<T, sqlx::Error> {
        T::get_pg_by_name(row, self)
    }
}

impl DbColIndex for usize {
    fn get_sqlite<T: FromDbCell>(self, row: &SqliteRow) -> Result<T, sqlx::Error> {
        T::get_sqlite_by_idx(row, self)
    }
    fn get_pg<T: FromDbCell>(self, row: &PgRow) -> Result<T, sqlx::Error> {
        T::get_pg_by_idx(row, self)
    }
}

impl DbRow {
    pub fn get<T: FromDbCell, I: DbColIndex>(&self, col: I) -> T {
        self.try_get(col)
            .unwrap_or_else(|e| panic!("failed to decode row column: {e}"))
    }

    pub fn try_get<T: FromDbCell, I: DbColIndex>(&self, col: I) -> Result<T, sqlx::Error> {
        match self {
            Self::Sqlite(r) => col.get_sqlite(r),
            Self::Postgres(r) => col.get_pg(r),
        }
    }

    pub fn try_get_idx<T: FromDbCell>(&self, idx: usize) -> Result<T, sqlx::Error> {
        self.try_get(idx)
    }
}

pub trait FromDbCell: Sized {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error>;
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error>;
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error>;
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error>;
}

impl FromDbCell for String {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
}

impl FromDbCell for Option<String> {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
}

impl FromDbCell for i64 {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get::<i64, _>(col)
            .or_else(|_| row.try_get::<i32, _>(col).map(i64::from))
            .or_else(|_| row.try_get::<i16, _>(col).map(i64::from))
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get::<i64, _>(idx)
            .or_else(|_| row.try_get::<i32, _>(idx).map(i64::from))
            .or_else(|_| row.try_get::<i16, _>(idx).map(i64::from))
    }
}

impl FromDbCell for Option<i64> {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get::<Option<i64>, _>(col)
            .or_else(|_| row.try_get::<Option<i32>, _>(col).map(|v| v.map(i64::from)))
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get::<Option<i64>, _>(idx)
            .or_else(|_| row.try_get::<Option<i32>, _>(idx).map(|v| v.map(i64::from)))
    }
}

impl FromDbCell for i32 {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get::<i32, _>(col)
            .or_else(|_| row.try_get::<i64, _>(col).map(|v| v as i32))
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get::<i32, _>(idx)
            .or_else(|_| row.try_get::<i64, _>(idx).map(|v| v as i32))
    }
}

impl FromDbCell for f64 {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get::<f64, _>(col)
            .or_else(|_| row.try_get::<f32, _>(col).map(f64::from))
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get::<f64, _>(idx)
            .or_else(|_| row.try_get::<f32, _>(idx).map(f64::from))
    }
}

impl FromDbCell for Option<f64> {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get::<Option<f64>, _>(col)
            .or_else(|_| row.try_get::<Option<f32>, _>(col).map(|v| v.map(f64::from)))
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get::<Option<f64>, _>(idx)
            .or_else(|_| row.try_get::<Option<f32>, _>(idx).map(|v| v.map(f64::from)))
    }
}

impl FromDbCell for bool {
    fn get_sqlite_by_name(row: &SqliteRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get(col)
    }
    fn get_sqlite_by_idx(row: &SqliteRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get(idx)
    }
    fn get_pg_by_name(row: &PgRow, col: &str) -> Result<Self, sqlx::Error> {
        row.try_get::<bool, _>(col)
            .or_else(|_| row.try_get::<i64, _>(col).map(|v| v != 0))
            .or_else(|_| row.try_get::<i32, _>(col).map(|v| v != 0))
    }
    fn get_pg_by_idx(row: &PgRow, idx: usize) -> Result<Self, sqlx::Error> {
        row.try_get::<bool, _>(idx)
            .or_else(|_| row.try_get::<i64, _>(idx).map(|v| v != 0))
            .or_else(|_| row.try_get::<i32, _>(idx).map(|v| v != 0))
    }
}

pub trait FromDbRow: Sized {
    fn from_db_row(row: &DbRow) -> Result<Self, sqlx::Error>;
}

impl<T: FromDbCell> FromDbRow for (T,) {
    fn from_db_row(row: &DbRow) -> Result<Self, sqlx::Error> {
        Ok((row.try_get_idx(0)?,))
    }
}

macro_rules! impl_from_db_row_tuple {
    ( $( ($idx:tt, $T:ident) ),+ ) => {
        impl<$($T: FromDbCell),+> FromDbRow for ($($T,)+) {
            fn from_db_row(row: &DbRow) -> Result<Self, sqlx::Error> {
                Ok(( $( row.try_get_idx::<$T>($idx)?, )+ ))
            }
        }
    };
}

impl_from_db_row_tuple!((0, A), (1, B));
impl_from_db_row_tuple!((0, A), (1, B), (2, C));
impl_from_db_row_tuple!((0, A), (1, B), (2, C), (3, D));
impl_from_db_row_tuple!((0, A), (1, B), (2, C), (3, D), (4, E));
impl_from_db_row_tuple!((0, A), (1, B), (2, C), (3, D), (4, E), (5, F));
impl_from_db_row_tuple!((0, A), (1, B), (2, C), (3, D), (4, E), (5, F), (6, G));
impl_from_db_row_tuple!(
    (0, A),
    (1, B),
    (2, C),
    (3, D),
    (4, E),
    (5, F),
    (6, G),
    (7, H)
);

#[derive(Clone, Debug)]
pub enum DbValue {
    Text(String),
    OptText(Option<String>),
    Int(i64),
    OptInt(Option<i64>),
    Float(f64),
    OptFloat(Option<f64>),
    Bool(bool),
}

impl From<String> for DbValue {
    fn from(v: String) -> Self {
        Self::Text(v)
    }
}
impl From<&String> for DbValue {
    fn from(v: &String) -> Self {
        Self::Text(v.clone())
    }
}
impl From<&str> for DbValue {
    fn from(v: &str) -> Self {
        Self::Text(v.to_owned())
    }
}
impl From<&&str> for DbValue {
    fn from(v: &&str) -> Self {
        Self::Text((*v).to_owned())
    }
}
impl From<Option<String>> for DbValue {
    fn from(v: Option<String>) -> Self {
        Self::OptText(v)
    }
}
impl From<&Option<String>> for DbValue {
    fn from(v: &Option<String>) -> Self {
        Self::OptText(v.clone())
    }
}
impl From<Option<&str>> for DbValue {
    fn from(v: Option<&str>) -> Self {
        Self::OptText(v.map(str::to_owned))
    }
}
impl From<i64> for DbValue {
    fn from(v: i64) -> Self {
        Self::Int(v)
    }
}
impl From<&i64> for DbValue {
    fn from(v: &i64) -> Self {
        Self::Int(*v)
    }
}
impl From<i32> for DbValue {
    fn from(v: i32) -> Self {
        Self::Int(i64::from(v))
    }
}
impl From<u32> for DbValue {
    fn from(v: u32) -> Self {
        Self::Int(i64::from(v))
    }
}
impl From<u16> for DbValue {
    fn from(v: u16) -> Self {
        Self::Int(i64::from(v))
    }
}
impl From<usize> for DbValue {
    fn from(v: usize) -> Self {
        Self::Int(v as i64)
    }
}
impl From<Option<i64>> for DbValue {
    fn from(v: Option<i64>) -> Self {
        Self::OptInt(v)
    }
}
impl From<&Option<i64>> for DbValue {
    fn from(v: &Option<i64>) -> Self {
        Self::OptInt(*v)
    }
}
impl From<Option<i32>> for DbValue {
    fn from(v: Option<i32>) -> Self {
        Self::OptInt(v.map(i64::from))
    }
}
impl From<f64> for DbValue {
    fn from(v: f64) -> Self {
        Self::Float(v)
    }
}
impl From<&f64> for DbValue {
    fn from(v: &f64) -> Self {
        Self::Float(*v)
    }
}
impl From<Option<f64>> for DbValue {
    fn from(v: Option<f64>) -> Self {
        Self::OptFloat(v)
    }
}
impl From<&Option<f64>> for DbValue {
    fn from(v: &Option<f64>) -> Self {
        Self::OptFloat(*v)
    }
}
impl From<u64> for DbValue {
    fn from(v: u64) -> Self {
        Self::Int(v as i64)
    }
}
impl From<bool> for DbValue {
    fn from(v: bool) -> Self {
        Self::Bool(v)
    }
}
impl From<&bool> for DbValue {
    fn from(v: &bool) -> Self {
        Self::Bool(*v)
    }
}
impl From<&i32> for DbValue {
    fn from(v: &i32) -> Self {
        Self::Int(i64::from(*v))
    }
}
impl From<&u32> for DbValue {
    fn from(v: &u32) -> Self {
        Self::Int(i64::from(*v))
    }
}

fn bind_sqlite<'a>(
    mut q: sqlx::query::Query<'a, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'a>>,
    args: &'a [DbValue],
) -> sqlx::query::Query<'a, sqlx::Sqlite, sqlx::sqlite::SqliteArguments<'a>> {
    for a in args {
        q = match a {
            DbValue::Text(v) => q.bind(v.as_str()),
            DbValue::OptText(v) => q.bind(v.as_deref()),
            DbValue::Int(v) => q.bind(*v),
            DbValue::OptInt(v) => q.bind(*v),
            DbValue::Float(v) => q.bind(*v),
            DbValue::OptFloat(v) => q.bind(*v),
            DbValue::Bool(v) => q.bind(*v),
        };
    }
    q
}

fn bind_pg<'a>(
    mut q: sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments>,
    args: &'a [DbValue],
) -> sqlx::query::Query<'a, sqlx::Postgres, sqlx::postgres::PgArguments> {
    for a in args {
        q = match a {
            DbValue::Text(v) => q.bind(v.as_str()),
            DbValue::OptText(v) => q.bind(v.as_deref()),
            DbValue::Int(v) => q.bind(*v),
            DbValue::OptInt(v) => q.bind(*v),
            DbValue::Float(v) => q.bind(*v),
            DbValue::OptFloat(v) => q.bind(*v),
            DbValue::Bool(v) => q.bind(*v),
        };
    }
    q
}

/// Translates portable SQLite-flavored SQL into PostgreSQL-native SQL:
/// - `?N` -> `$N` and sequential `?` -> `$1`, `$2`, ... (ignoring single-quoted literals)
/// - `INSERT OR IGNORE INTO ...` -> `INSERT INTO ... ON CONFLICT DO NOTHING`
/// - `CURRENT_TIMESTAMP` identifier -> `to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')`
pub fn translate_sqlite_to_pg(sql: &str) -> String {
    let trimmed = sql.trim();
    let (body, append_conflict_nothing) =
        if trimmed.len() >= 22 && trimmed[..22].eq_ignore_ascii_case("INSERT OR IGNORE INTO ") {
            (format!("INSERT INTO {}", &trimmed[22..]), true)
        } else {
            (trimmed.to_owned(), false)
        };

    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len() + 48);
    let mut i = 0usize;
    let mut seq_idx = 1usize;
    let mut in_single = false;

    while i < bytes.len() {
        let ch = bytes[i] as char;
        if in_single {
            out.push(ch);
            if ch == '\'' {
                if i + 1 < bytes.len() && bytes[i + 1] == b'\'' {
                    out.push('\'');
                    i += 2;
                    continue;
                }
                in_single = false;
            }
            i += 1;
            continue;
        }
        if ch == '\'' {
            in_single = true;
            out.push(ch);
            i += 1;
            continue;
        }
        if ch == '?' {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end].is_ascii_digit() {
                end += 1;
            }
            out.push('$');
            if end > start {
                out.push_str(&body[start..end]);
                i = end;
            } else {
                out.push_str(&seq_idx.to_string());
                seq_idx += 1;
                i += 1;
            }
            continue;
        }
        if (ch == 'C' || ch == 'c')
            && i + 17 <= bytes.len()
            && body[i..i + 17].eq_ignore_ascii_case("CURRENT_TIMESTAMP")
        {
            let prev_ident =
                i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || bytes[i - 1] == b'_');
            let next_ident = i + 17 < bytes.len()
                && (bytes[i + 17].is_ascii_alphanumeric() || bytes[i + 17] == b'_');
            if !prev_ident && !next_ident {
                out.push_str(PG_UTC_NOW_SQL);
                i += 17;
                continue;
            }
        }
        out.push(ch);
        i += 1;
    }

    if append_conflict_nothing && !out.to_ascii_uppercase().contains("ON CONFLICT") {
        let no_semi = out.trim_end().trim_end_matches(';');
        return format!("{no_semi} ON CONFLICT DO NOTHING");
    }
    out
}

pub enum DbExecRef<'a, 't: 'a> {
    SqlitePool(&'a SqlitePool),
    PostgresPool(&'a PgPool),
    SqliteTx(&'a mut sqlx::Transaction<'t, sqlx::Sqlite>),
    PostgresTx(&'a mut sqlx::Transaction<'t, sqlx::Postgres>),
}

pub trait IntoDbExec<'a, 't: 'a> {
    fn into_db_exec(self) -> DbExecRef<'a, 't>;
}

impl<'a> IntoDbExec<'a, 'a> for &'a DbPool {
    fn into_db_exec(self) -> DbExecRef<'a, 'a> {
        match self {
            DbPool::Sqlite(p) => DbExecRef::SqlitePool(p),
            DbPool::Postgres(p) => DbExecRef::PostgresPool(p),
        }
    }
}

impl<'a, 't: 'a> IntoDbExec<'a, 't> for &'a mut DbTx<'t> {
    fn into_db_exec(self) -> DbExecRef<'a, 't> {
        match self {
            DbTx::Sqlite(tx) => DbExecRef::SqliteTx(tx),
            DbTx::Postgres(tx) => DbExecRef::PostgresTx(tx),
        }
    }
}

pub struct DbQuery<'q> {
    sql: &'q str,
    args: Vec<DbValue>,
}

pub fn query(sql: &str) -> DbQuery<'_> {
    DbQuery {
        sql,
        args: Vec::new(),
    }
}

impl<'q> DbQuery<'q> {
    pub fn bind<T: Into<DbValue>>(mut self, val: T) -> Self {
        self.args.push(val.into());
        self
    }

    pub async fn execute<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<DbQueryResult, sqlx::Error> {
        match exec.into_db_exec() {
            DbExecRef::SqlitePool(p) => {
                let res = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .execute(p)
                    .await?;
                Ok(DbQueryResult {
                    rows_affected: res.rows_affected(),
                })
            }
            DbExecRef::SqliteTx(tx) => {
                let res = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .execute(&mut **tx)
                    .await?;
                Ok(DbQueryResult {
                    rows_affected: res.rows_affected(),
                })
            }
            DbExecRef::PostgresPool(p) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let res = bind_pg(sqlx::query(&pg_sql), &self.args).execute(p).await?;
                Ok(DbQueryResult {
                    rows_affected: res.rows_affected(),
                })
            }
            DbExecRef::PostgresTx(tx) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let res = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .execute(&mut **tx)
                    .await?;
                Ok(DbQueryResult {
                    rows_affected: res.rows_affected(),
                })
            }
        }
    }

    pub async fn fetch_one<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<DbRow, sqlx::Error> {
        match exec.into_db_exec() {
            DbExecRef::SqlitePool(p) => {
                let row = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .fetch_one(p)
                    .await?;
                Ok(DbRow::Sqlite(row))
            }
            DbExecRef::SqliteTx(tx) => {
                let row = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .fetch_one(&mut **tx)
                    .await?;
                Ok(DbRow::Sqlite(row))
            }
            DbExecRef::PostgresPool(p) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let row = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .fetch_one(p)
                    .await?;
                Ok(DbRow::Postgres(row))
            }
            DbExecRef::PostgresTx(tx) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let row = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .fetch_one(&mut **tx)
                    .await?;
                Ok(DbRow::Postgres(row))
            }
        }
    }

    pub async fn fetch_optional<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<Option<DbRow>, sqlx::Error> {
        match exec.into_db_exec() {
            DbExecRef::SqlitePool(p) => {
                let row = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .fetch_optional(p)
                    .await?;
                Ok(row.map(DbRow::Sqlite))
            }
            DbExecRef::SqliteTx(tx) => {
                let row = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(DbRow::Sqlite))
            }
            DbExecRef::PostgresPool(p) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let row = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .fetch_optional(p)
                    .await?;
                Ok(row.map(DbRow::Postgres))
            }
            DbExecRef::PostgresTx(tx) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let row = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .fetch_optional(&mut **tx)
                    .await?;
                Ok(row.map(DbRow::Postgres))
            }
        }
    }

    pub async fn fetch_all<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<Vec<DbRow>, sqlx::Error> {
        match exec.into_db_exec() {
            DbExecRef::SqlitePool(p) => {
                let rows = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .fetch_all(p)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Sqlite).collect())
            }
            DbExecRef::SqliteTx(tx) => {
                let rows = bind_sqlite(sqlx::query(self.sql), &self.args)
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Sqlite).collect())
            }
            DbExecRef::PostgresPool(p) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let rows = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .fetch_all(p)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Postgres).collect())
            }
            DbExecRef::PostgresTx(tx) => {
                let pg_sql = translate_sqlite_to_pg(self.sql);
                let rows = bind_pg(sqlx::query(&pg_sql), &self.args)
                    .fetch_all(&mut **tx)
                    .await?;
                Ok(rows.into_iter().map(DbRow::Postgres).collect())
            }
        }
    }
}

pub struct DbQueryScalar<'q, T> {
    inner: DbQuery<'q>,
    _marker: std::marker::PhantomData<T>,
}

pub fn query_scalar<T: FromDbCell>(sql: &str) -> DbQueryScalar<'_, T> {
    DbQueryScalar {
        inner: query(sql),
        _marker: std::marker::PhantomData,
    }
}

impl<'q, T: FromDbCell> DbQueryScalar<'q, T> {
    pub fn bind<V: Into<DbValue>>(mut self, val: V) -> Self {
        self.inner = self.inner.bind(val);
        self
    }

    pub async fn fetch_one<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<T, sqlx::Error> {
        let row = self.inner.fetch_one(exec).await?;
        row.try_get_idx(0)
    }

    pub async fn fetch_optional<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<Option<T>, sqlx::Error> {
        let Some(row) = self.inner.fetch_optional(exec).await? else {
            return Ok(None);
        };
        Ok(Some(row.try_get_idx(0)?))
    }

    pub async fn fetch_all<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<Vec<T>, sqlx::Error> {
        let rows = self.inner.fetch_all(exec).await?;
        rows.into_iter().map(|r| r.try_get_idx(0)).collect()
    }
}

pub struct DbQueryAs<'q, T> {
    inner: DbQuery<'q>,
    _marker: std::marker::PhantomData<T>,
}

pub fn query_as<T: FromDbRow>(sql: &str) -> DbQueryAs<'_, T> {
    DbQueryAs {
        inner: query(sql),
        _marker: std::marker::PhantomData,
    }
}

impl<'q, T: FromDbRow> DbQueryAs<'q, T> {
    pub fn bind<V: Into<DbValue>>(mut self, val: V) -> Self {
        self.inner = self.inner.bind(val);
        self
    }

    pub async fn fetch_one<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<T, sqlx::Error> {
        let row = self.inner.fetch_one(exec).await?;
        T::from_db_row(&row)
    }

    pub async fn fetch_optional<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<Option<T>, sqlx::Error> {
        let Some(row) = self.inner.fetch_optional(exec).await? else {
            return Ok(None);
        };
        Ok(Some(T::from_db_row(&row)?))
    }

    pub async fn fetch_all<'e, 't: 'e, E: IntoDbExec<'e, 't>>(
        self,
        exec: E,
    ) -> Result<Vec<T>, sqlx::Error> {
        let rows = self.inner.fetch_all(exec).await?;
        rows.into_iter().map(|r| T::from_db_row(&r)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_sqlite_sql_to_postgres_safely() {
        assert_eq!(
            translate_sqlite_to_pg("SELECT * FROM devices WHERE id=? AND name='what?' AND zone=?"),
            "SELECT * FROM devices WHERE id=$1 AND name='what?' AND zone=$2"
        );
        assert_eq!(
            translate_sqlite_to_pg(
                "SELECT * FROM alarms WHERE (?1 IS NULL OR status=?1) AND (?2 IS NULL OR device_id=?2)"
            ),
            "SELECT * FROM alarms WHERE ($1 IS NULL OR status=$1) AND ($2 IS NULL OR device_id=$2)"
        );
        assert_eq!(
            translate_sqlite_to_pg(
                "INSERT OR IGNORE INTO roles(name,description) VALUES(?,'it''s ? ok')"
            ),
            "INSERT INTO roles(name,description) VALUES($1,'it''s ? ok') ON CONFLICT DO NOTHING"
        );
        assert_eq!(
            translate_sqlite_to_pg("UPDATE devices SET updated=CURRENT_TIMESTAMP WHERE id=?"),
            format!("UPDATE devices SET updated={PG_UTC_NOW_SQL} WHERE id=$1")
        );
    }

    #[tokio::test]
    async fn db_pool_sqlite_crud_tx_and_row_decoders() {
        let pool = DbPool::connect("sqlite::memory:").await.unwrap();
        pool.init_schema().await.unwrap();
        assert_eq!(pool.dialect_name(), "sqlite");

        let mut tx = pool.begin().await.unwrap();
        query("INSERT OR IGNORE INTO devices(id,name) VALUES(?,?)")
            .bind("34020000001320009999")
            .bind("双引擎测试设备")
            .execute(&mut tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();

        let (id, name): (String, String) = query_as("SELECT id,name FROM devices WHERE id=?")
            .bind("34020000001320009999")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(id, "34020000001320009999");
        assert_eq!(name, "双引擎测试设备");

        let exists: bool = query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=?)")
            .bind("34020000001320009999")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert!(exists);
    }

    #[tokio::test]
    async fn sqlite_pool_applies_pragmas_on_every_connection_and_purges_sessions() {
        let mut path = std::env::temp_dir();
        path.push(format!(
            "wvp_pool_pragma_{}_{}.db",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let url = format!(
            "sqlite://{}?mode=rwc",
            path.to_string_lossy().replace('\\', "/")
        );
        let pool = DbPool::connect(&url).await.unwrap();
        pool.init_schema().await.unwrap();

        let sqlite = pool.as_sqlite().unwrap();
        let (c1, c2, c3, c4) = tokio::join!(
            sqlite.acquire(),
            sqlite.acquire(),
            sqlite.acquire(),
            sqlite.acquire(),
        );
        let mut conns = [c1.unwrap(), c2.unwrap(), c3.unwrap(), c4.unwrap()];
        for conn in &mut conns {
            let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
                .fetch_one(&mut **conn)
                .await
                .unwrap();
            let timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
                .fetch_one(&mut **conn)
                .await
                .unwrap();
            let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
                .fetch_one(&mut **conn)
                .await
                .unwrap();
            assert_eq!(
                fk, 1,
                "foreign_keys must be enabled on every pooled connection"
            );
            assert_eq!(
                timeout, 5000,
                "busy_timeout must be 5000ms on every pooled connection"
            );
            assert_eq!(mode.to_ascii_lowercase(), "wal");
        }
        drop(conns);

        // Verify expired session purge removes only expired entries.
        query("INSERT INTO sessions(k,v,deadline) VALUES('expired','old',1)")
            .execute(&pool)
            .await
            .unwrap();
        query("INSERT INTO sessions(k,v,deadline) VALUES('active','live',NULL)")
            .execute(&pool)
            .await
            .unwrap();
        let purged = pool.purge_expired_sessions().await.unwrap();
        assert_eq!(purged, 1);
        let rem: Vec<String> = query_scalar("SELECT k FROM sessions")
            .fetch_all(&pool)
            .await
            .unwrap();
        assert_eq!(rem, vec!["active"]);

        pool.close().await;
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }
}
