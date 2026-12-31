package com.zanshin.desk

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PairingTest {
    private fun pc(
        id: String,
        createdAt: Long,
        name: String = "PC $id"
    ) = Computer(
        id = id,
        name = name,
        hostname = "host-$id",
        isOnline = true,
        lastSeen = 123,
        createdAt = createdAt,
        platform = "windows",
        accountId = "acc"
    )

    @Test
    fun canStartPairingBlocksSecondTapWhileCreatingOrShowingCode() {
        assertTrue(canStartPairing(PairingUiState.Hidden))
        assertTrue(canStartPairing(PairingUiState.Error("Сеть недоступна")))
        assertFalse(canStartPairing(PairingUiState.Loading))
        assertFalse(canStartPairing(PairingUiState.Ready(PairingCode("AAAA-BBBB", 1))))
    }

    @Test
    fun findNewlyPairedComputerReturnsComputerMissingFromBaseline() {
        val baseline = setOf("c1")
        val list = listOf(pc("c1", 100), pc("c2", 200, "Домашний ПК"))
        val found = findNewlyPairedComputer(list, baseline)
        assertEquals("c2", found?.id)
        assertEquals("Домашний ПК", found?.name)
    }

    @Test
    fun findNewlyPairedComputerPicksNewestWhenSeveralAppear() {
        val list = listOf(pc("c2", 200), pc("c3", 500), pc("c4", 300))
        assertEquals("c3", findNewlyPairedComputer(list, setOf("c1"))?.id)
    }

    @Test
    fun findNewlyPairedComputerWaitsUntilBackendConfirms() {
        // Пока backend не вернул новый компьютер, подтверждения нет.
        assertNull(findNewlyPairedComputer(emptyList(), setOf("c1")))
        assertNull(findNewlyPairedComputer(listOf(pc("c1", 100)), setOf("c1")))
    }

    @Test
    fun findNewlyPairedComputerHandlesKnownComputer() {
        // Если тот же компьютер уже был в списке, это ещё не подтверждение
        // новой привязки: ждём запись, которой раньше не было.
        val list = listOf(pc("c1", 100))
        assertNull(findNewlyPairedComputer(list, setOf("c1")))
        // Появился новый компьютер — подтверждение привязки, даже если старый на месте.
        assertEquals("c2", findNewlyPairedComputer(listOf(pc("c1", 100), pc("c2", 200)), setOf("c1"))?.id)
        assertEquals("c1", findNewlyPairedComputer(list, setOf("c0"))?.id)
        // Существующий компьютер, сменивший статус/поля, не считается новым.
        val updated = listOf(pc("c1", 100).copy(isOnline = true, clientDeviceName = "Vivo X300"))
        assertNull(findNewlyPairedComputer(updated, setOf("c1")))
    }

    @Test
    fun clientDeviceNameCombinesManufacturerAndModelWithoutDuplication() {
        assertEquals("Vivo X300", clientDeviceName("vivo", "X300"))
        assertEquals("Vivo X300", clientDeviceName("vivo", "vivo X300"))
        assertEquals("Google Pixel 9 Pro", clientDeviceName("Google", "Pixel 9 Pro"))
        assertEquals("Pixel 9 Pro", clientDeviceName("", "Pixel 9 Pro"))
        assertEquals("Vivo", clientDeviceName("vivo", "  "))
        assertNull(clientDeviceName(null, null))
        assertNull(clientDeviceName("  ", ""))
    }

    @Test
    fun androidClientDeviceCarriesOnlySafeFields() {
        val device = androidClientDevice(
            manufacturer = "vivo",
            model = "Vivo X300",
            release = "16",
            sdkInt = 36
        )
        assertEquals(ClientDeviceInfo(
            name = "Vivo X300",
            model = "Vivo X300",
            platform = "android",
            osVersion = "Android 16"
        ), device)

        // Платформа всегда android, даже если версия ОС неизвестна.
        val fallback = androidClientDevice(manufacturer = null, model = null, release = null, sdkInt = 0)
        assertEquals("android", fallback.platform)
        assertNull(fallback.name)
        assertNull(fallback.model)
        assertNull(fallback.osVersion)

        val sdkOnly = androidClientDevice(manufacturer = "Google", model = "Pixel", release = " ", sdkInt = 35)
        assertEquals("Android API 35", sdkOnly.osVersion)
        assertEquals("Google Pixel", sdkOnly.name)

        // В JSON уходят только четыре безопасных поля: ни IP, ни серийника, ни токенов.
        val json = HttpJson.encodeToString(ClientDeviceInfo.serializer(), device)
        val keys = Regex("\"([a-zA-Z]+)\":").findAll(json).map { it.groupValues[1] }.toSet()
        assertEquals(setOf("name", "model", "platform", "osVersion"), keys)
        assertFalse(json.contains("ip", ignoreCase = true))
        assertFalse(json.contains("serial", ignoreCase = true))
        assertFalse(json.contains("token", ignoreCase = true))
    }

    @Test
    fun computerDecodesDeviceFieldsAndOldPayloadStaysValid() {
        val json = """{
          "id":"c1","name":"Домашний ПК","hostname":"HOME-PC","isOnline":true,
          "lastSeen":123,"createdAt":100,"platform":"windows","accountId":"acc",
          "lastConnectedAt":123,"clientDeviceName":"Vivo X300","clientDeviceModel":"Vivo X300",
          "clientDevicePlatform":"android","clientDeviceOsVersion":"Android 16",
          "clientLastActiveAt":456
        }"""
        val modern = HttpJson.decodeFromString(Computer.serializer(), json)
        assertEquals("Vivo X300", modern.clientDeviceName)
        assertEquals("Vivo X300", modern.clientDeviceModel)
        assertEquals("android", modern.clientDevicePlatform)
        assertEquals("Android 16", modern.clientDeviceOsVersion)
        assertEquals(456L, modern.clientLastActiveAt)

        // Ответ сервера 0.7.0 без новых полей по-прежнему разбирается.
        val legacy = HttpJson.decodeFromString(
            Computer.serializer(),
            """{"id":"c1","name":"PC","hostname":"h","isOnline":false,"createdAt":1,
                "platform":"windows","accountId":"acc"}"""
        )
        assertNull(legacy.clientDeviceName)
        assertNull(legacy.clientLastActiveAt)
    }
}
