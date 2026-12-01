//! Lists the tasks in a data directory, and optionally adds one:
//! `cargo run -p lohtty-tasks --example tasks_probe -- <dir> [add line]`.

use lohtty_tasks::chrono::Local;
use lohtty_tasks::{Store, parse_changes};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let dir = args
        .next()
        .map(Into::into)
        .or_else(lohtty_tasks::default_data_dir)
        .ok_or("no data dir")?;
    let mut store = Store::open(&dir)?;
    let line: Vec<String> = args.collect();
    if !line.is_empty() {
        let uuid = store.add(&parse_changes(&line.join(" "), &Local::now())?)?;
        println!("added {uuid}");
    }
    for t in store.tasks()? {
        println!(
            "{:>3} {:?} {:5.2} {:<12} {:<20} {:?} {:?}",
            t.id.map(|i| i.to_string()).unwrap_or_default(),
            t.status,
            t.urgency,
            t.project.as_deref().unwrap_or("-"),
            t.description,
            t.tags,
            t.priority,
        );
    }
    Ok(())
}
