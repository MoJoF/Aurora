//! Точка входа `aurora-admin`. Коды выхода: 0 — команда исполнена; 1 — отклонена или ошибка; 2 — неверный вызов.

use std::process::ExitCode;

use aurora_admin::{Cli, USAGE, keygen, load_key, parse, render, send, sign};
use aurora_owner_auth::{Reply, ReplyStatus};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cli = match parse(&args, |name| std::env::var(name).ok()) {
        Ok(cli) => cli,
        Err(e) => {
            eprintln!("aurora-admin: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match execute(cli) {
        Ok(None) => ExitCode::SUCCESS,
        Ok(Some(reply)) => {
            println!("{}", render(&reply));
            if reply.status == ReplyStatus::Ok {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(e) => {
            eprintln!("aurora-admin: {e}");
            ExitCode::FAILURE
        }
    }
}

fn execute(cli: Cli) -> Result<Option<Reply>, String> {
    match cli {
        Cli::Help => {
            println!("{USAGE}");
            Ok(None)
        }
        Cli::Keygen { id, out } => {
            let entry = keygen(id, &out)?;
            println!(
                "закрытый ключ записан в {} — храните его только на своём компьютере и не передавайте.\n\
                 добавьте в конфигурацию guardian (и ядра):\n\n{entry}",
                out.display()
            );
            Ok(None)
        }
        Cli::PublicKey { key } => {
            println!("{}", aurora_admin::owner_key_entry(&load_key(&key)?));
            Ok(None)
        }
        Cli::Guardian { connection, action } => {
            let key = load_key(&connection.key)?;
            send(&connection.address, &sign(&key, &connection.node, action)?).map(Some)
        }
        Cli::Core { connection, action } => {
            let key = load_key(&connection.key)?;
            send(&connection.address, &sign(&key, &connection.node, action)?).map(Some)
        }
    }
}
