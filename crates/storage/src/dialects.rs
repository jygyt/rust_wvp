//! Multi-dialect SQL schema migration and query parameter adapters:
//! SQLite, PostgreSQL, MySQL 8.0, KingbaseES (PG-compatible mode), and Dameng DM8.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SqlDialect {
    Sqlite,
    Postgres,
    MySql,
    KingbaseES,
    Dm8,
}

pub fn parse_dialect_from_url(url: &str) -> Result<SqlDialect, String> {
    let lower = url.trim().to_ascii_lowercase();
    if lower.starts_with("sqlite:") {
        Ok(SqlDialect::Sqlite)
    } else if lower.starts_with("postgres://") || lower.starts_with("postgresql://") {
        Ok(SqlDialect::Postgres)
    } else if lower.starts_with("mysql://") || lower.starts_with("mariadb://") {
        Ok(SqlDialect::MySql)
    } else if lower.starts_with("kingbase://") || lower.starts_with("kingbase8://") {
        Ok(SqlDialect::KingbaseES)
    } else if lower.starts_with("dm://") || lower.starts_with("dm8://") {
        Ok(SqlDialect::Dm8)
    } else {
        Err(format!("Unsupported SQL dialect URL: {url}"))
    }
}

fn convert_pg_column_line(line: &str, dialect: SqlDialect) -> String {
    let trimmed = line.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("UNIQUE(")
        || trimmed.starts_with("PRIMARY KEY(")
        || trimmed.starts_with("CHECK(")
    {
        return line.to_owned();
    }
    let trailing_comma = trimmed.ends_with(',');
    let body = trimmed.trim_end_matches(',').trim();
    let mut parts = body.splitn(2, char::is_whitespace);
    let col = parts.next().unwrap_or("");
    let mut rest = parts.next().unwrap_or("").trim().to_owned();

    let is_key_col =
        rest.contains("PRIMARY KEY") || rest.contains("UNIQUE") || rest.contains("REFERENCES");

    match dialect {
        SqlDialect::MySql => {
            if rest.starts_with("BIGSERIAL PRIMARY KEY") {
                rest = rest.replacen(
                    "BIGSERIAL PRIMARY KEY",
                    "BIGINT NOT NULL AUTO_INCREMENT PRIMARY KEY",
                    1,
                );
            } else if rest.starts_with("TEXT") {
                let replacement = if is_key_col { "VARCHAR(191)" } else { "TEXT" };
                rest = rest.replacen("TEXT", replacement, 1);
            } else if rest.starts_with("JSONB") {
                rest = rest.replacen("JSONB", "JSON", 1);
            } else if rest.starts_with("DOUBLE PRECISION") {
                rest = rest.replacen("DOUBLE PRECISION", "DOUBLE", 1);
            }
            rest = rest
                .replace(
                    "TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')",
                    "TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP",
                )
                .replace("TIMESTAMPTZ NOT NULL DEFAULT NOW()", "TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP")
                .replace("TIMESTAMPTZ", "TIMESTAMP");
        }
        SqlDialect::Dm8 => {
            if rest.starts_with("BIGSERIAL PRIMARY KEY") {
                rest = rest.replacen(
                    "BIGSERIAL PRIMARY KEY",
                    "BIGINT IDENTITY(1,1) PRIMARY KEY",
                    1,
                );
            } else if rest.starts_with("TEXT") {
                let replacement = if is_key_col { "VARCHAR(255)" } else { "CLOB" };
                rest = rest.replacen("TEXT", replacement, 1);
            } else if rest.starts_with("JSONB") {
                rest = rest.replacen("JSONB", "CLOB", 1);
            } else if rest.starts_with("DOUBLE PRECISION") {
                rest = rest.replacen("DOUBLE PRECISION", "DOUBLE", 1);
            }
            rest = rest
                .replace(
                    "TEXT NOT NULL DEFAULT to_char(CURRENT_TIMESTAMP AT TIME ZONE 'UTC', 'YYYY-MM-DD HH24:MI:SS')",
                    "TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL",
                )
                .replace("TIMESTAMPTZ NOT NULL DEFAULT NOW()", "TIMESTAMP DEFAULT CURRENT_TIMESTAMP NOT NULL")
                .replace("TIMESTAMPTZ", "TIMESTAMP");
        }
        _ => {}
    }

    let suffix = if trailing_comma { "," } else { "" };
    format!("  {col} {rest}{suffix}")
}

fn translate_pg_schema(pg_sql: &str, dialect: SqlDialect) -> String {
    let mut out = Vec::new();
    match dialect {
        SqlDialect::MySql => out.push("-- Generated MySQL 8.0 migration DDL (utf8mb4)".to_owned()),
        SqlDialect::Dm8 => out.push("-- Generated Dameng DM8 migration DDL".to_owned()),
        _ => {}
    }
    let mut in_table = false;
    for line in pg_sql.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.to_ascii_uppercase().starts_with("CREATE INDEX ") {
            if dialect == SqlDialect::MySql {
                // Skip partial PostgreSQL WHERE predicates and strip DESC if needed for compatibility.
                let base = trimmed
                    .split(" WHERE ")
                    .next()
                    .unwrap_or(trimmed)
                    .trim_end_matches(';');
                out.push(format!("{};", base.replace("IF NOT EXISTS ", "")));
            } else {
                let base = trimmed
                    .split(" WHERE ")
                    .next()
                    .unwrap_or(trimmed)
                    .trim_end_matches(';');
                out.push(format!("{base};"));
            }
            continue;
        }
        if trimmed
            .to_ascii_uppercase()
            .starts_with("CREATE TABLE IF NOT EXISTS ")
        {
            in_table = true;
            out.push(trimmed.to_owned());
            continue;
        }
        if in_table && trimmed == ");" {
            in_table = false;
            match dialect {
                SqlDialect::MySql => {
                    out.push(
                        ") ENGINE=InnoDB DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_unicode_ci;"
                            .to_owned(),
                    );
                }
                SqlDialect::Dm8 => {
                    out.push(");".to_owned());
                }
                _ => out.push(trimmed.to_owned()),
            }
            continue;
        }
        if in_table {
            out.push(convert_pg_column_line(line, dialect));
        } else {
            out.push(trimmed.to_owned());
        }
    }
    out.join("\n")
}

pub fn schema_for_dialect(dialect: SqlDialect) -> String {
    match dialect {
        SqlDialect::Sqlite => crate::SCHEMA_SQL.to_owned(),
        SqlDialect::Postgres => crate::SCHEMA_PG_SQL.to_owned(),
        SqlDialect::KingbaseES => {
            format!(
                "-- KingbaseES (PostgreSQL compatibility mode)\nSET client_encoding = 'UTF8';\n{}",
                crate::SCHEMA_PG_SQL
            )
        }
        SqlDialect::MySql => translate_pg_schema(crate::SCHEMA_PG_SQL, SqlDialect::MySql),
        SqlDialect::Dm8 => translate_pg_schema(crate::SCHEMA_PG_SQL, SqlDialect::Dm8),
    }
}

/// Rewrite `?` positional placeholders to the target dialect's native placeholder style.
pub fn rewrite_placeholders(sql: &str, dialect: SqlDialect) -> String {
    if matches!(dialect, SqlDialect::Sqlite | SqlDialect::MySql) {
        return sql.to_owned();
    }
    let prefix = match dialect {
        SqlDialect::Postgres | SqlDialect::KingbaseES => '$',
        SqlDialect::Dm8 => ':',
        _ => unreachable!(),
    };
    let mut out = String::with_capacity(sql.len() + 16);
    let mut idx = 1usize;
    let mut in_single_quote = false;
    for ch in sql.chars() {
        if ch == '\'' {
            in_single_quote = !in_single_quote;
            out.push(ch);
        } else if ch == '?' && !in_single_quote {
            out.push(prefix);
            out.push_str(&idx.to_string());
            idx += 1;
        } else {
            out.push(ch);
        }
    }
    out
}

pub fn fenced_update_device_sql(dialect: SqlDialect) -> String {
    let base = "UPDATE devices SET device_status=?,device_reason=?,status_updated=CURRENT_TIMESTAMP WHERE id=? AND lease_epoch=?";
    rewrite_placeholders(base, dialect)
}

pub fn split_migration_statements(sql: &str) -> Vec<String> {
    sql.split(';')
        .map(str::trim)
        .filter(|s| {
            !s.is_empty()
                && s.lines()
                    .any(|l| !l.trim().is_empty() && !l.trim().starts_with("--"))
        })
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repo::extract_table_names;
    use SqlDialect::*;

    #[test]
    fn all_five_dialects_have_table_parity_and_placeholders() {
        assert_eq!(parse_dialect_from_url("sqlite://a.db").unwrap(), Sqlite);
        assert_eq!(
            parse_dialect_from_url("postgres://u:p@127.0.0.1/db").unwrap(),
            Postgres
        );
        assert_eq!(
            parse_dialect_from_url("mysql://u:p@127.0.0.1/db").unwrap(),
            MySql
        );
        assert_eq!(
            parse_dialect_from_url("kingbase://u:p@127.0.0.1/db").unwrap(),
            KingbaseES
        );
        assert_eq!(
            parse_dialect_from_url("dm://u:p@127.0.0.1:5236/WVP").unwrap(),
            Dm8
        );

        let expected = extract_table_names(crate::SCHEMA_SQL);
        for d in [Sqlite, Postgres, MySql, KingbaseES, Dm8] {
            let ddl = schema_for_dialect(d);
            let tables = extract_table_names(&ddl);
            assert_eq!(tables, expected, "table mismatch for dialect {d:?}");
            let fenced = fenced_update_device_sql(d);
            assert!(
                fenced.to_ascii_lowercase().contains("lease_epoch"),
                "missing fencing guard in {d:?}: {fenced}"
            );
            assert!(!split_migration_statements(&ddl).is_empty());
        }

        let mysql_ddl = schema_for_dialect(MySql);
        assert!(mysql_ddl.contains("ENGINE=InnoDB DEFAULT CHARSET=utf8mb4"));
        assert!(mysql_ddl.contains("AUTO_INCREMENT"));
        assert!(
            !mysql_ddl.to_ascii_uppercase().contains("ON CONFLICT"),
            "MySQL DDL must not contain PostgreSQL ON CONFLICT"
        );

        let dm_ddl = schema_for_dialect(Dm8);
        assert!(dm_ddl.contains("IDENTITY(1,1)"));
        assert!(dm_ddl.contains("CLOB"));
        assert!(
            !dm_ddl.to_ascii_uppercase().contains("ON CONFLICT"),
            "DM8 DDL must not contain PostgreSQL ON CONFLICT"
        );

        for d in [Sqlite, Postgres, MySql, KingbaseES, Dm8] {
            let ddl = schema_for_dialect(d);
            for required in [
                "s3_targets",
                "s3_routes",
                "record_stream_bindings",
                "pending_record_hooks",
                "local_copy",
                "public_endpoint",
                "auto_upload_local",
                "record_tag",
                "idx_cloud_records_start_id",
                "idx_s3_upload_jobs_status_retry",
            ] {
                assert!(ddl.contains(required), "{d:?} DDL missing {required}");
            }
            assert!(
                !ddl.contains("agent_node"),
                "{d:?} DDL should not contain removed agent_node column"
            );
        }

        let kb_ddl = schema_for_dialect(KingbaseES);
        assert!(kb_ddl.contains("KingbaseES"));

        let q = "SELECT * FROM devices WHERE id=? AND lease_epoch=?";
        assert_eq!(
            rewrite_placeholders(q, Postgres),
            "SELECT * FROM devices WHERE id=$1 AND lease_epoch=$2"
        );
        assert_eq!(
            rewrite_placeholders(q, KingbaseES),
            "SELECT * FROM devices WHERE id=$1 AND lease_epoch=$2"
        );
        assert_eq!(
            rewrite_placeholders(q, Dm8),
            "SELECT * FROM devices WHERE id=:1 AND lease_epoch=:2"
        );
        assert_eq!(rewrite_placeholders(q, MySql), q);
        assert_eq!(rewrite_placeholders(q, Sqlite), q);
    }
}
