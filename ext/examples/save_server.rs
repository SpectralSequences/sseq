//! Serve a save to jobs in other processes and on other machines.
//!
//! ```text
//! cargo run --release --example save_server -- <save> [--bind 0.0.0.0:0] [--host NAME]
//! ```
//!
//! The server holds the database file and announces itself in `<save.db>.addr`, readable only by
//! its owner; any job that opens the save while the announcement names a live server sends its SQL
//! there. Stop it with Ctrl-C or SIGTERM: the announcement is removed, and jobs still running
//! retry until a new server announces itself.

const USAGE: &str = "usage: save_server <save> [--bind ADDR] [--host NAME]";

/// Serve the save until interrupted.
fn main() -> anyhow::Result<()> {
    ext::utils::init_logging()?;
    let mut args = std::env::args().skip(1);
    let mut save = None;
    let mut bind = "0.0.0.0:0".to_owned();
    let mut host = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--bind" => bind = args.next().ok_or_else(|| anyhow::anyhow!(USAGE))?,
            "--host" => host = Some(args.next().ok_or_else(|| anyhow::anyhow!(USAGE))?),
            _ if save.is_none() => save = Some(arg),
            _ => anyhow::bail!(USAGE),
        }
    }
    let save = save.ok_or_else(|| anyhow::anyhow!(USAGE))?;

    let server = ext::save::remote::serve(save.as_ref(), &bind, host.as_deref())?;
    println!("serving {save} at {}", server.addr);

    let (tx, rx) = std::sync::mpsc::channel();
    #[cfg(unix)]
    ctrlc::set_handler(move || {
        let _ = tx.send(());
    })?;
    #[cfg(not(unix))]
    let _keep = tx;
    let _ = rx.recv();
    // Dropping the server removes the announcement. SQLite's journal makes stopping inside a
    // transaction as safe as stopping between two.
    drop(server);
    Ok(())
}
