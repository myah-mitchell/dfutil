use clap::Parser;

fn main() {
    let cli = dfutil::cli::Cli::parse();
    match dfutil::cli::run(cli) {
        Ok(code) => std::process::exit(code),
        Err(error) => {
            // An error can quote a release, a file, or a command's output.
            let message = dfutil::util::clean_lines(&format!("{error:#}"));
            eprintln!("dfutil: {message}");
            std::process::exit(2);
        }
    }
}
