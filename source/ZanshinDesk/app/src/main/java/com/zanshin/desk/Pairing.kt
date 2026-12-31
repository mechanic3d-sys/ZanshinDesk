package com.zanshin.desk

import android.os.Build

/** Интервал опроса списка компьютеров, пока диалог с кодом открыт. */
const val PAIRING_POLL_INTERVAL_MS = 2_000L

/** Текст уведомления после подтверждённой backend привязки компьютера. */
const val PAIRING_SUCCESS_MESSAGE = "Компьютер успешно подключён"

/**
 * 0.7.1: можно ли начинать создание нового кода привязки.
 *
 * Повторное нажатие на кнопку «Подключить компьютер», пока код уже создаётся
 * или диалог с кодом открыт, не должно запускать второй запрос.
 */
fun canStartPairing(state: PairingUiState): Boolean = state is PairingUiState.Hidden ||
    state is PairingUiState.Error

/**
 * 0.7.1: ищет компьютер, который Windows Host только что привязал по коду.
 *
 * [baselineIds] — идентификаторы компьютеров, которые уже были в списке до
 * показа кода. Новый компьютер — это запись, которой раньше не было (backend
 * создаёт для каждой привязки отдельную запись). Пока такой записи нет,
 * подтверждения от backend нет и диалог закрывать нельзя.
 */
fun findNewlyPairedComputer(
    computers: List<Computer>,
    baselineIds: Set<String>
): Computer? = computers
    .filter { it.id !in baselineIds }
    .maxByOrNull { it.createdAt }

/**
 * Человекочитаемое имя телефона для Host: «Vivo X300», иначе модель, иначе
 * «Телефон Android». Пустые значения не отправляются.
 */
fun clientDeviceName(manufacturer: String?, model: String?): String? {
    val maker = manufacturer?.trim().orEmpty()
    // Build.MANUFACTURER обычно в нижнем регистре («vivo»), а показываем «Vivo».
    val brand = maker.replaceFirstChar { it.uppercaseChar() }
    val modelName = model?.trim().orEmpty()
    if (modelName.isEmpty()) return brand.ifEmpty { null }
    if (brand.isEmpty()) return modelName
    if (modelName.length > maker.length && modelName.startsWith(maker, ignoreCase = true)) {
        return brand + modelName.substring(maker.length)
    }
    return "$brand $modelName"
}

/**
 * Безопасные данные этого телефона для передачи на backend при создании кода.
 * Только имя, модель, платформа и версия ОС: без IP-адреса, серийного номера,
 * рекламного идентификатора и любых токенов.
 */
fun androidClientDevice(
    manufacturer: String? = Build.MANUFACTURER,
    model: String? = Build.MODEL,
    release: String? = Build.VERSION.RELEASE,
    sdkInt: Int = Build.VERSION.SDK_INT
): ClientDeviceInfo {
    val cleanModel = model?.trim()?.takeIf { it.isNotEmpty() }
    val version = release?.trim()?.takeIf { it.isNotEmpty() }?.let { "Android $it" }
        ?: sdkInt.takeIf { it > 0 }?.let { "Android API $it" }
    return ClientDeviceInfo(
        name = clientDeviceName(manufacturer, cleanModel),
        model = cleanModel,
        platform = "android",
        osVersion = version
    )
}
