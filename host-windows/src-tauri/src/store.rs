//! The host token lives in Windows Credential Manager, never in a plain file.

use keyring::{Entry, Error};

use crate::api::Session;

fn entry() -> Result<Entry, String> {
    Entry::new("ZanshinDesk Host", "host-session")
        .map_err(|_| "Хранилище учётных данных Windows недоступно.".to_string())
}

pub fn load() -> Result<Option<Session>, String> {
    match entry()?.get_password() {
        Ok(raw) => serde_json::from_str(&raw)
            .map(Some)
            .map_err(|_| "Сохранённая привязка повреждена.".to_string()),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err("Не удалось прочитать сохранённую привязку.".to_string()),
    }
}

pub fn save(session: &Session) -> Result<(), String> {
    let raw = serde_json::to_string(session).map_err(|_| "Ошибка сохранения.".to_string())?;
    entry()?
        .set_password(&raw)
        .map_err(|_| "Не удалось сохранить привязку.".to_string())
}

pub fn clear() -> Result<(), String> {
    match entry()?.delete_credential() {
        Ok(()) | Err(Error::NoEntry) => Ok(()),
        Err(_) => Err("Не удалось удалить сохранённую привязку.".to_string()),
    }
}
