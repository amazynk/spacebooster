//! The `spacebooster` binary.

fn main() -> std::process::ExitCode {
    spacebooster_cli::launched();
    spacebooster_cli::run()
}
