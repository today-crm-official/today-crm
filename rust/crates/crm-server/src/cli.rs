//! Служебные команды: `today-crm-server backup create` и другие. Их вызывают обновлятор, облачный исполнитель,
//! ночные копии и администратор через `docker compose exec`. Прежде это были скрипты Node из scripts/, поэтому
//! аргументы, строки вывода и коды выхода остались прежними.
mod account;
mod backup;
mod cloud;
mod contacts;
mod dialogs;
mod health;

use std::{env, error::Error, path::PathBuf, process::ExitCode};

type Result<T> = std::result::Result<T, Box<dyn Error>>;

const HELP: &str = "Использование: today-crm-server [команда]

Без команды запускает CRM.

  backup create [каталог]    копия базы и файлов
  backup verify <копия>      проверить копию
  backup restore <копия>     развернуть копию на пустое место
  backup replace <копия>     откат: текущие данные в сторону, копию на их место
  healthcheck                код 0, если CRM отвечает
  contact-phones [--apply]   телефоны контактов по маске
  split-contact-names [база] [--apply]
                             имена контактов на «Имя» и «Фамилию»
  clear-telegram-dialogs <канал> [--apply <отпечаток>]
                             переписка отключённого рабочего аккаунта Telegram
  cloud-account <действие>   вход владельца, только для службы облака
  cloud-start                запуск CRM компании в облаке
  help                       эта справка";

pub enum Next {
    /// Команда выполнена, процесс закончен.
    Done(ExitCode),
    /// Команды нет или она только проверила условия запуска.
    Serve,
}

pub fn run() -> Next {
    let mut args = env::args().skip(1);
    let Some(name) = args.next() else {
        return Next::Serve;
    };
    let args: Vec<String> = args.collect();
    let done = match name.as_str() {
        "backup" => backup::run(&args),
        "healthcheck" => health::run(),
        "contact-phones" => contacts::phones(&args),
        "split-contact-names" => contacts::names(&args),
        "clear-telegram-dialogs" => dialogs::run(&args),
        // Ответ читает исполнитель, причина отказа ему не нужна: в ней могли бы оказаться данные компании.
        "cloud-account" => {
            return Next::Done(
                account::run(&args).map_or(ExitCode::FAILURE, |()| ExitCode::SUCCESS),
            );
        }
        "cloud-start" => match cloud::first_start() {
            Ok(()) => return Next::Serve,
            Err(error) => Err(error),
        },
        "help" | "--help" | "-h" => {
            println!("{HELP}");
            Ok(())
        }
        // Опечатка в команде не должна запускать второй сервер на той же базе.
        _ => Err(format!("Нет команды {name}\n\n{HELP}").into()),
    };
    Next::Done(match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    })
}

// Файл базы скриптов обслуживания. Без него SQLite создал бы пустую базу.
fn database(path: Option<&str>) -> Result<PathBuf> {
    let path = path.map_or_else(crm_core::db::file_path, PathBuf::from);
    if !path.is_file() {
        return Err(format!("База не найдена: {}", path.display()).into());
    }
    Ok(path)
}
