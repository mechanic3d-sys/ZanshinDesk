use crate::error::AppError;
use crate::models::{ClientDeviceDto, HostRegisterRequest};
use crate::security::{normalize_pairing_code, PAIRING_CODE_LEN};

/// Same shape as `ClientDeviceDto` after trimming/normalising, so the database
/// layer never sees raw user input.
pub type ValidatedClientDevice = ClientDeviceDto;

const CLIENT_DEVICE_TEXT_MAX: usize = 80;
const CLIENT_DEVICE_PLATFORM_MAX: usize = 32;
const CLIENT_DEVICE_OS_VERSION_MAX: usize = 32;

fn normalize_device_label(
    value: Option<&str>,
    max_chars: usize,
    field: &str,
) -> Result<Option<String>, AppError> {
    let Some(raw) = value else {
        return Ok(None);
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > max_chars {
        return Err(AppError::bad_request(
            "invalid_client_device",
            format!("Поле clientDevice.{field} не должно превышать {max_chars} символов."),
        ));
    }
    if trimmed.chars().any(|ch| ch.is_control()) {
        return Err(AppError::bad_request(
            "invalid_client_device",
            format!("Поле clientDevice.{field} содержит недопустимые управляющие символы."),
        ));
    }
    if !trimmed
        .chars()
        .all(|ch| !ch.is_control() && !matches!(ch, '<' | '>' | '&' | '"' | '\'' | '\\'))
    {
        return Err(AppError::bad_request(
            "invalid_client_device",
            format!("Поле clientDevice.{field} содержит недопустимые символы."),
        ));
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates the optional Android device info sent with a pairing-code request.
/// Only the four user-facing fields are accepted; unknown keys are ignored by the
/// deserializer. `None` (no `clientDevice`) stays `None` for 0.7.0 compatibility.
pub fn validate_client_device(
    device: Option<ClientDeviceDto>,
) -> Result<Option<ClientDeviceDto>, AppError> {
    let Some(device) = device else {
        return Ok(None);
    };

    let name = normalize_device_label(device.name.as_deref(), CLIENT_DEVICE_TEXT_MAX, "name")?;
    let model = normalize_device_label(device.model.as_deref(), CLIENT_DEVICE_TEXT_MAX, "model")?;
    let os_version = normalize_device_label(
        device.os_version.as_deref(),
        CLIENT_DEVICE_OS_VERSION_MAX,
        "osVersion",
    )?;
    if let Some(version) = os_version.as_deref() {
        if !version
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | ' ' | '-'))
        {
            return Err(AppError::bad_request(
                "invalid_client_device",
                "Поле clientDevice.osVersion может содержать только латинские буквы, цифры, '.', '_', '-' и пробел.",
            ));
        }
    }

    let platform = match device.platform.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(raw) => {
            if raw.chars().count() > CLIENT_DEVICE_PLATFORM_MAX {
                return Err(AppError::bad_request(
                    "invalid_client_device",
                    format!(
                        "Поле clientDevice.platform не должно превышать {CLIENT_DEVICE_PLATFORM_MAX} символов."
                    ),
                ));
            }
            if !raw
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
            {
                return Err(AppError::bad_request(
                    "invalid_client_device",
                    "Поле clientDevice.platform может содержать только латинские буквы, цифры, '.', '_' и '-'.",
                ));
            }
            Some(raw.to_ascii_lowercase())
        }
    };

    let validated = ClientDeviceDto {
        name,
        model,
        platform,
        os_version,
    };
    if validated.is_empty() {
        Ok(None)
    } else {
        Ok(Some(validated))
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedHostRegistration {
    pub pairing_code: String,
    pub name: String,
    pub hostname: String,
    pub platform: String,
    pub public_key: Option<String>,
}

pub fn validate_id_token(token: &str) -> Result<(), AppError> {
    if token.trim().is_empty() || token.len() > 16_384 {
        return Err(AppError::bad_request(
            "invalid_google_token",
            "Поле idToken обязательно и не должно быть пустым.",
        ));
    }
    Ok(())
}

/// Normalizes an email address to lowercase and validates its basic structure.
/// Used for OTP challenges and provider emails; returns `None` for anything that
/// is not a plain ASCII mailbox.
pub fn normalize_email(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.is_empty()
        || trimmed.len() > 254
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return None;
    }
    let (local, domain) = trimmed.split_once('@')?;
    if local.is_empty() || local.len() > 64 || domain.is_empty() || domain.len() > 253 {
        return None;
    }
    if domain.contains('@')
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
        || domain.contains("..")
    {
        return None;
    }
    if !local
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ".!#$%&'*+/=?^_`{|}~-".contains(ch))
    {
        return None;
    }
    if !domain
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == '.')
    {
        return None;
    }
    if domain
        .split('.')
        .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
    {
        return None;
    }
    Some(trimmed.to_ascii_lowercase())
}

pub fn validate_email_address(input: &str) -> Result<String, AppError> {
    normalize_email(input).ok_or_else(|| {
        AppError::bad_request(
            "invalid_email",
            "Введите корректный адрес электронной почты, например user@example.com.",
        )
    })
}

pub fn validate_email_code(code: &str) -> Result<String, AppError> {
    let trimmed = code.trim();
    if trimmed.len() != 6 || !trimmed.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(AppError::bad_request(
            "invalid_email_code",
            "Код из письма состоит из 6 цифр.",
        ));
    }
    Ok(trimmed.to_string())
}

pub fn validate_exchange_ticket(ticket: &str) -> Result<(), AppError> {
    let trimmed = ticket.trim();
    if trimmed.is_empty()
        || trimmed.len() > 256
        || trimmed
            .chars()
            .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(AppError::bad_request(
            "invalid_exchange_ticket",
            "Некорректный одноразовый билет входа.",
        ));
    }
    Ok(())
}

pub fn validate_refresh_token(token: &str) -> Result<(), AppError> {
    if token.trim().is_empty() || token.len() > 512 {
        return Err(AppError::bad_request(
            "invalid_refresh_token",
            "Поле refreshToken обязательно.",
        ));
    }
    Ok(())
}

pub fn validate_host_registration(
    request: HostRegisterRequest,
) -> Result<ValidatedHostRegistration, AppError> {
    let pairing_code = normalize_pairing_code(&request.pairing_code).ok_or_else(|| {
        AppError::bad_request(
            "invalid_pairing_code",
            format!(
                "Код привязки должен содержать {PAIRING_CODE_LEN} символов (например, ABCD-EFGH)."
            ),
        )
    })?;

    let hostname = request.hostname.trim().to_string();
    if hostname.is_empty() || hostname.chars().count() > 253 {
        return Err(AppError::bad_request(
            "invalid_hostname",
            "Hostname обязателен и не должен превышать 253 символа.",
        ));
    }
    if !hostname
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '.' | '_'))
    {
        return Err(AppError::bad_request(
            "invalid_hostname",
            "Hostname может содержать только латинские буквы, цифры, '-', '.' и '_'.",
        ));
    }

    let platform = request.platform.trim().to_ascii_lowercase();
    if platform.is_empty() || platform.len() > 32 {
        return Err(AppError::bad_request(
            "invalid_platform",
            "Platform обязателен и не должен превышать 32 символа.",
        ));
    }
    if !platform
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    {
        return Err(AppError::bad_request(
            "invalid_platform",
            "Platform может содержать только латинские буквы, цифры, '-', '_' и '.'.",
        ));
    }

    let public_key = match request.public_key {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else if trimmed.len() < 16 || trimmed.len() > 8_192 {
                return Err(AppError::bad_request(
                    "invalid_public_key",
                    "publicKey должен содержать от 16 до 8192 символов.",
                ));
            } else if trimmed.chars().any(|ch| ch.is_control()) {
                return Err(AppError::bad_request(
                    "invalid_public_key",
                    "publicKey содержит недопустимые управляющие символы.",
                ));
            } else {
                Some(trimmed.to_string())
            }
        }
        None => None,
    };

    let provided_name = request.name.unwrap_or_default().trim().to_string();
    let name = if provided_name.is_empty() {
        hostname.clone()
    } else {
        provided_name
    };
    if name.chars().count() > 100 {
        return Err(AppError::bad_request(
            "invalid_name",
            "Название компьютера не должно превышать 100 символов.",
        ));
    }
    if name.chars().any(|ch| ch.is_control()) {
        return Err(AppError::bad_request(
            "invalid_name",
            "Название компьютера содержит недопустимые управляющие символы.",
        ));
    }

    Ok(ValidatedHostRegistration {
        pairing_code,
        name,
        hostname,
        platform,
        public_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_request() -> HostRegisterRequest {
        HostRegisterRequest {
            pairing_code: "ABCD-EFGH".into(),
            hostname: "Home-PC".into(),
            platform: "Windows".into(),
            public_key: None,
            name: None,
        }
    }

    #[test]
    fn normalizes_valid_registration() {
        let result = validate_host_registration(valid_request()).unwrap();
        assert_eq!(result.pairing_code, "ABCDEFGH");
        assert_eq!(result.name, "Home-PC");
        assert_eq!(result.platform, "windows");
    }

    #[test]
    fn rejects_bad_hostname_and_platform() {
        let mut request = valid_request();
        request.hostname = "bad host\nname".into();
        assert!(validate_host_registration(request).is_err());

        let mut request = valid_request();
        request.platform = "windows; DROP TABLE computers".into();
        assert!(validate_host_registration(request).is_err());
    }

    #[test]
    fn rejects_long_name_and_control_characters() {
        let mut request = valid_request();
        request.name = Some("x".repeat(101));
        assert!(validate_host_registration(request).is_err());

        let mut request = valid_request();
        request.name = Some("PC\u{0000}".into());
        assert!(validate_host_registration(request).is_err());
    }

    #[test]
    fn uses_hostname_when_name_is_omitted() {
        let result = validate_host_registration(valid_request()).unwrap();
        assert_eq!(result.name, "Home-PC");
    }

    #[test]
    fn normalizes_and_validates_emails() {
        assert_eq!(
            normalize_email("  User.Name+tag@Example.COM ").as_deref(),
            Some("user.name+tag@example.com")
        );
        for bad in [
            "",
            "plain",
            "@example.com",
            "user@",
            "user@localhost",
            "a b@example.com",
            "user@example..com",
            "user@-example.com",
            "два@example.com",
            "a@b@c.com",
        ] {
            assert!(normalize_email(bad).is_none(), "should reject {bad:?}");
        }
    }

    #[test]
    fn validates_six_digit_email_code() {
        assert_eq!(validate_email_code(" 123456 ").unwrap(), "123456");
        assert!(validate_email_code("12345").is_err());
        assert!(validate_email_code("12345a").is_err());
        assert!(validate_email_code("1234567").is_err());
    }

    fn device(
        name: Option<&str>,
        model: Option<&str>,
        platform: Option<&str>,
        os_version: Option<&str>,
    ) -> ClientDeviceDto {
        ClientDeviceDto {
            name: name.map(str::to_string),
            model: model.map(str::to_string),
            platform: platform.map(str::to_string),
            os_version: os_version.map(str::to_string),
        }
    }

    #[test]
    fn accepts_absent_or_empty_client_device() {
        assert!(validate_client_device(None).unwrap().is_none());
        assert!(validate_client_device(Some(device(None, None, None, None)))
            .unwrap()
            .is_none());
        assert!(
            validate_client_device(Some(device(Some("  "), Some(""), Some(" "), Some(""))))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn normalizes_client_device_fields() {
        let validated = validate_client_device(Some(device(
            Some("  Vivo X300  "),
            Some("vivo X300"),
            Some("Android"),
            Some("Android 16"),
        )))
        .unwrap()
        .unwrap();
        assert_eq!(validated.name.as_deref(), Some("Vivo X300"));
        assert_eq!(validated.model.as_deref(), Some("vivo X300"));
        assert_eq!(validated.platform.as_deref(), Some("android"));
        assert_eq!(validated.os_version.as_deref(), Some("Android 16"));
    }

    #[test]
    fn rejects_unsafe_client_device_fields() {
        // Control characters in any free-text field.
        assert!(
            validate_client_device(Some(device(Some("Vivo\nX300"), None, None, None))).is_err()
        );
        assert!(validate_client_device(Some(device(None, Some("m\u{0000}"), None, None))).is_err());
        // Too long.
        let long = "x".repeat(81);
        assert!(validate_client_device(Some(device(Some(&long), None, None, None))).is_err());
        assert!(
            validate_client_device(Some(device(None, None, None, Some(&"1".repeat(33))))).is_err()
        );
        // Platform is a strict token.
        for bad in ["android; DROP TABLE computers", "андроид", "android 16"] {
            assert!(
                validate_client_device(Some(device(None, None, Some(bad), None))).is_err(),
                "platform {bad:?} should be rejected"
            );
        }
        // OS version allows spaces/dots/dashes but nothing else.
        for bad in ["16<script>", "16/17", "16\u{0007}"] {
            assert!(
                validate_client_device(Some(device(None, None, None, Some(bad)))).is_err(),
                "osVersion {bad:?} should be rejected"
            );
        }
        // Allow-listed characters are accepted; anything outside them is rejected.
        assert!(validate_client_device(Some(device(
            None,
            None,
            Some("android_16-x.1"),
            Some("Android 16.1 beta-2")
        )))
        .is_ok());
        for bad in [
            "Android <16>",
            "Android & beta",
            "\"quoted\"",
            "Android 16 (beta)",
        ] {
            assert!(
                validate_client_device(Some(device(None, None, None, Some(bad)))).is_err(),
                "osVersion {bad:?} should be rejected"
            );
        }
    }
}
