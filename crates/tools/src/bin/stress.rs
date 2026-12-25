use wvp_tools::stress::run_tier;

fn parse_tiers(args: &[String]) -> Vec<usize> {
    if let Some(pos) = args.iter().position(|a| a == "--tiers")
        && let Some(raw) = args.get(pos + 1)
    {
        let parsed: Vec<usize> = raw
            .split(',')
            .filter_map(|s| s.trim().parse::<usize>().ok())
            .filter(|&n| n > 0)
            .collect();
        if !parsed.is_empty() {
            return parsed;
        }
    }
    vec![50, 100, 300, 500]
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let tiers = parse_tiers(&args);
    let mut reports = Vec::with_capacity(tiers.len());
    for tier in tiers {
        reports.push(run_tier(tier).await);
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&reports).expect("serialize stress reports")
    );
}
