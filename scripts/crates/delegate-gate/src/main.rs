// SPDX-License-Identifier: LicenseRef-JorisJonkers-Proprietary-1.0
//! Thin entrypoint: the hook logic lives in the library so the unit tests can
//! cover it; this stays the one executable line they cannot.

fn main() {
    std::process::exit(delegate_gate::run_cli(
        &std::env::args().skip(1).collect::<Vec<_>>(),
        &mut std::io::stdin(),
        &mut std::io::stdout(),
    ));
}
