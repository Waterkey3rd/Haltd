//! Run with `cargo run -p haltd-session --example mock_control`.
//! This exercises the typed adapter boundary, not the live DAP or CLI transports.
use haltd_session::{Command, Reply, Result, SessionKernel};
use probe_api::ConnectCfg;
use probe_mock::MockProbe;

fn main() -> Result<()> {
    let kernel = SessionKernel::connect(Box::new(MockProbe::new()), ConnectCfg::default())?;
    let dap = kernel.acquire()?;
    let first = dap.stamp();
    dap.submit(first, Command::Halt)?.wait()?;
    dap.submit(first, Command::StepInstruction)?.wait()?;
    assert_eq!(
        dap.submit(first, Command::IsHalted)?.wait()?,
        Reply::Halted(true)
    );
    println!(
        "DAP: {} generation {} halted",
        first.session_id, first.generation
    );

    let cli = kernel.handoff(&dap)?;
    let next = cli.stamp();
    let denied = dap.submit(first, Command::Resume).unwrap_err();
    println!("Former controller rejected: {denied}");
    drop(dap);
    cli.submit(next, Command::Resume)?.wait()?;
    assert_eq!(
        cli.submit(next, Command::IsHalted)?.wait()?,
        Reply::Halted(false)
    );
    println!(
        "CLI: {} generation {} running",
        next.session_id, next.generation
    );
    kernel.shutdown()
}
