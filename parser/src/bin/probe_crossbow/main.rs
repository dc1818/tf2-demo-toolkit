mod model;
mod replay;

use std::{env, error::Error, io, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = env::args_os().skip(1);
    let Some(demo) = args.next().filter(|_| args.next().is_none()) else {
        return Err("usage: probe_crossbow <sourcetv.dem>".into());
    };
    let report = replay::probe(&PathBuf::from(demo))?;
    serde_json::to_writer_pretty(io::stdout().lock(), &report)?;
    Ok(())
}
