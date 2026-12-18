use std::io::Write;
use std::process::ExitCode;

use bteams::{Cli, Client, endpoint, run};
use clap::Parser;

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = async {
        let endpoints = endpoint::candidates(&cli.overrides())?;
        let client = Client::connect_any(endpoints).await?;
        let mut stdout = std::io::stdout();
        run(&cli, &client, &mut |text| {
            let _ = stdout.write_all(text.as_bytes());
            let _ = stdout.flush();
        })
        .await
    }
    .await;
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("bteams: {error}");
            ExitCode::FAILURE
        }
    }
}
