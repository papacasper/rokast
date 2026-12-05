//! Privileged helper for one rokast mirror. Started once by pkexec or sudo; it is not a shell.
//! Allow-listed requests arrive on stdin. Extra arguments are refused so a sudoers rule can name
//! this binary with no arguments and still be the whole privilege.

fn main() {
    if std::env::args().len() > 1 {
        eprintln!("rokast-helper: takes no arguments");
        std::process::exit(2);
    }
    rokast_core::privops::serve();
}
