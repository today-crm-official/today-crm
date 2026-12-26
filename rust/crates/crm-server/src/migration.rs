//! Переезд из другой CRM, сетевая часть: клиенты ОМА и Битрикс24 и выгрузка в папку задания.
//! Папку читают план и перенос,
//! поэтому имена, права и содержимое файлов те же, что у Node: выгрузку, начатую одним сервером,
//! продолжает другой.
//!
//! Вход для исполнителя (runner) и маршрутов (routes) — source::Source.
pub mod amo_client;
pub mod amo_export;
pub mod bitrix_client;
pub mod bitrix_export;
pub mod bitrix_records;
pub mod disk;
pub mod egress;
pub mod error;
pub mod js;
pub mod routes;
pub mod runner;
pub mod source;
