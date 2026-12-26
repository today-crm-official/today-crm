//! Источник переезда: ОМА по токену или Битрикс24 по вебхуку (createSourceClient). Исполнитель и
//! маршруты работают через него и разницы между источниками не видят.
use super::{
    amo_client::{self, AmoClient},
    amo_export::{self, Options},
    bitrix_client::BitrixClient,
    bitrix_export,
    error::{Cancel, Result},
};
use serde_json::Value;
use std::{path::Path, time::Duration};

/// Адрес задания принадлежит порталу Битрикс24.
pub fn is_bitrix(url: &str) -> bool {
    url.strip_prefix("https://")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(portal, zone)| !portal.is_empty() && zone.starts_with("bitrix24."))
}
pub fn source_name(url: &str) -> &'static str {
    if is_bitrix(url) {
        "Битрикс24"
    } else {
        "ОМА"
    }
}

pub enum Source {
    Amo(AmoClient),
    Bitrix(BitrixClient),
}
impl Source {
    /// token — токен ОМА или адрес вебхука. timeout — срок одного запроса к API (None — две
    /// минуты), cancel обрывает запрос и паузу перед повтором сразу.
    pub fn new(url: &str, token: &str, timeout: Option<Duration>, cancel: Cancel) -> Result<Self> {
        let timeout = timeout.unwrap_or(amo_client::REQUEST);
        if is_bitrix(url) {
            BitrixClient::new(url, token, timeout, cancel).map(Self::Bitrix)
        } else {
            AmoClient::new(url, token, timeout, cancel).map(Self::Amo)
        }
    }
    /// Новый сигнал для следующих вызовов: у счёта воронок клиент один, а срок у каждого свой.
    pub fn set_cancel(&mut self, cancel: Cancel) {
        match self {
            Self::Amo(client) => client.cancel = cancel,
            Self::Bitrix(client) => client.cancel = cancel,
        }
    }
    /// Название аккаунта, сотрудники и воронки.
    pub async fn overview(&self) -> Result<Value> {
        match self {
            Self::Amo(client) => amo_export::overview(client).await,
            Self::Bitrix(client) => bitrix_export::overview(client).await,
        }
    }
    /// Источник принимает токен.
    pub async fn check(&self) -> Result<()> {
        match self {
            Self::Amo(client) => client.get("/api/v4/account", &[]).await?,
            Self::Bitrix(client) => client.check().await?,
        };
        Ok(())
    }
    /// Число сделок воронки.
    pub async fn count(&self, pipeline: i64) -> Result<u64> {
        match self {
            Self::Amo(client) => amo_export::count(client, pipeline).await,
            Self::Bitrix(client) => bitrix_export::count(client, pipeline).await,
        }
    }
    /// Воронка в папку dir. → summary.json.
    pub async fn export_pipeline(
        &self,
        pipeline: i64,
        dir: &Path,
        options: &Options<'_>,
    ) -> Result<Value> {
        match self {
            Self::Amo(client) => amo_export::export_pipeline(client, pipeline, dir, options).await,
            Self::Bitrix(client) => {
                bitrix_export::export(client, Some(pipeline), dir, options).await
            }
        }
    }
    /// Контакты и компании без сделок в папку dir. → summary.json.
    pub async fn export_loose(&self, dir: &Path, options: &Options<'_>) -> Result<Value> {
        match self {
            Self::Amo(client) => amo_export::export_loose(client, dir, options).await,
            Self::Bitrix(client) => bitrix_export::export(client, None, dir, options).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_is_told_by_the_address() {
        assert_eq!(source_name("https://a.bitrix24.ru"), "Битрикс24");
        assert_eq!(source_name("https://a.amocrm.ru"), "ОМА");
        assert_eq!(source_name("amo-csv:сделки.csv"), "ОМА");
        assert!(!is_bitrix("https://.bitrix24.ru") && !is_bitrix("https://a.b.bitrix24.ru"));
    }

    // Исполнитель уводит выгрузку в отдельную задачу tokio: её будущее обязано быть Send.
    #[test]
    fn export_can_be_spawned() {
        fn send<T: Send>(_: T) {}
        let cancel = Cancel::default();
        let source = Source::new("https://a.amocrm.ru", "token", None, cancel).unwrap();
        let options = Options::default();
        send(source.export_pipeline(1, Path::new("x"), &options));
        send(source.export_loose(Path::new("x"), &options));
        send(source.overview());
        send(source.count(1));
        send(source.check());
    }
}
