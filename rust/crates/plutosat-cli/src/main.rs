//! plutosat: command-line tools for the PlutoSAT PL cores. They work
//! without the daemon and take the same per-core locks (flock on
//! /dev/uioN), so the two never drive one core at once.

mod awgn;
mod common;
mod nbiq;
mod prbs;
mod regs;
mod rx;
mod selftest;
mod tx;

use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "plutosat", version, about = "PlutoSAT PL core tools (DVB-S2 TX/RX, nbiq, rx-awgn, ts-prbs, self-test)")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// DVB-S2 transmitter (dvbs2-tx)
    Tx(tx::TxArgs),
    /// DVB-S2 receiver (dvbs2-rx)
    Rx(rx::RxArgs),
    /// narrowband IQ channels (nbiq)
    Nbiq(nbiq::NbiqArgs),
    /// RX self-test noise source (rx-awgn)
    Awgn(awgn::AwgnArgs),
    /// test transport stream (ts-prbs)
    #[command(subcommand)]
    Prbs(prbs::PrbsCmd),
    /// DVB-S2 loopback self-test (dvbs2-selftest)
    Selftest(selftest::SelftestArgs),
    /// show / set core registers through the register maps
    Regs(regs::RegsArgs),
}

fn main() {
    let cli = Cli::parse();
    let r = match cli.cmd {
        Cmd::Tx(a) => tx::main(a).map(|_| 0),
        Cmd::Rx(a) => rx::main(a).map(|_| 0),
        Cmd::Nbiq(a) => nbiq::main(a).map(|_| 0),
        Cmd::Awgn(a) => awgn::main(a).map(|_| 0),
        Cmd::Prbs(c) => prbs::main(c),
        Cmd::Selftest(a) => selftest::main(a),
        Cmd::Regs(a) => regs::main(a).map(|_| 0),
    };
    match r {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("plutosat: {e}");
            std::process::exit(e.code);
        }
    }
}
