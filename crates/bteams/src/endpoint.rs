//! Finds the MCP server of the running app: the port is in the app's database, the token in the
//! OS keyring (or the database on a system without one), so the CLI needs no setup of its own.

use std::path::{Path, PathBuf};

use mcp::McpEndpoint;
use store::Store;
use store::account::Account;

pub const PORT_ENV: &str = "BTEAMS_PORT";
pub const TOKEN_ENV: &str = "BTEAMS_TOKEN";

/// The names `mcp::settings` saves the token under. The second is the database fallback on a
/// system without a keyring.
const TOKEN_SECRET: &str = "mcp.token";
const TOKEN_META: &str = "agents.token";

#[derive(Debug, Default, Clone)]
pub struct Overrides {
    pub port: Option<u16>,
    pub token: Option<String>,
    pub account: Option<String>,
    pub database: Option<PathBuf>,
}

pub fn url(port: u16) -> String {
    format!("http://127.0.0.1:{port}/mcp")
}

pub fn resolve(overrides: Overrides) -> Result<McpEndpoint, String> {
    if let (Some(port), Some(token)) = (overrides.port, overrides.token.clone()) {
        return Ok(McpEndpoint {
            url: url(port),
            token,
        });
    }
    let path = match &overrides.database {
        Some(path) => path.clone(),
        None => {
            let account = match &overrides.account {
                Some(name) => Account::named(name)?,
                None => Account::default(),
            };
            store::default_database_path(&account).map_err(|error| error.to_string())?
        }
    };
    let store = open_existing(&path)?;
    let port = overrides
        .port
        .unwrap_or_else(|| mcp::load_policy(&store).port);
    let token = match overrides.token {
        Some(token) => token,
        None => stored_token(&store)?,
    };
    Ok(McpEndpoint {
        url: url(port),
        token,
    })
}

/// `Store::open` creates a missing database, which would hide that the app never ran here.
fn open_existing(path: &Path) -> Result<Store, String> {
    if !path.exists() {
        return Err(format!(
            "no BradyTeams data at {}: start the app once, or pass --port and --token",
            path.display()
        ));
    }
    Store::open(path).map_err(|error| format!("cannot open {}: {error}", path.display()))
}

fn stored_token(store: &Store) -> Result<String, String> {
    let from_keyring = store.secret(TOKEN_SECRET).ok().flatten();
    let from_database = || store.meta(TOKEN_META).ok().flatten();
    from_keyring
        .or_else(from_database)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            "no MCP token yet: turn on the MCP server in BradyTeams Settings > MCP".to_owned()
        })
}
