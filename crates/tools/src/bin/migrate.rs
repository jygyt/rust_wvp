use sqlx::SqlitePool;
use wvp_tools::migrate::{LegacyDump, migrate_legacy_dump};

fn arg_val(args: &[String], flag: &str) -> Option<String> {
    args.windows(2)
        .find(|w| w[0] == flag)
        .map(|w| w[1].clone())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let input = arg_val(&args, "--input")
        .ok_or("usage: wvp-migrate --input <legacy.json> --db <target.db> [--old-root <dir>] [--new-root <dir>]")?;
    let db_path = arg_val(&args, "--db").ok_or("missing --db")?;
    let old_root = arg_val(&args, "--old-root").unwrap_or_else(|| "/opt/old_wvp/record".into());
    let new_root = arg_val(&args, "--new-root").unwrap_or_else(|| "/data/wvp/record".into());

    let raw = std::fs::read_to_string(&input)?;
    let dump: LegacyDump = serde_json::from_str(&raw)?;
    let url = if db_path.starts_with("sqlite:") {
        db_path
    } else {
        format!("sqlite://{db_path}?mode=rwc")
    };
    let db = SqlitePool::connect(&url).await?;
    wvp_storage::init_sqlite_schema(&db).await?;
    let rep = migrate_legacy_dump(&db, &dump, &old_root, &new_root).await?;
    println!("{}", serde_json::to_string_pretty(&rep)?);
    if !rep.parity_ok {
        return Err("migration parity check failed".into());
    }
    Ok(())
}
