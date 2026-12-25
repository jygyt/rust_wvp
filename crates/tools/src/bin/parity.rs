use wvp_tools::parity_report::generate_parity_report;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    let tasks = std::fs::read_to_string("docs/long-term-task.md")?;
    let parity = std::fs::read_to_string("docs/parity.md")?;
    let report = generate_parity_report(&tasks, &parity);
    if let Some(pos) = args.iter().position(|a| a == "--write")
        && let Some(out_path) = args.get(pos + 1)
    {
        std::fs::write(out_path, &report)?;
        println!("wrote {out_path}");
    } else {
        print!("{report}");
    }
    Ok(())
}
