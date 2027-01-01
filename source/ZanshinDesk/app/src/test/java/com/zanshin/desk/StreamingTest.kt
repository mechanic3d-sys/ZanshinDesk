package com.zanshin.desk

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class StreamingTest {

    @Test
    fun parsesSessionCreatedAndIceServers() {
        val raw = """
            {"type":"session_created","sessionId":"s-1","iceServers":[
              {"urls":["stun:stun.example.test:3478","turn:turn.example.test:3478?transport=udp"],"username":"u","credential":"p"},
              {"urls":"stun:stun2.example.test:3478"}
            ]}
        """.trimIndent()
        val message = parseSignalMessage(raw) as SignalMessage.SessionCreated
        assertEquals("s-1", message.sessionId)
        assertEquals(2, message.iceServers.size)
        assertEquals(2, message.iceServers[0].urls.size)
        assertEquals("u", message.iceServers[0].username)
        assertEquals("p", message.iceServers[0].credential)
        assertEquals(listOf("stun:stun2.example.test:3478"), message.iceServers[1].urls)
        assertNull(message.iceServers[1].username)
    }

    @Test
    fun parsesAnswerIceStreamStateAndErrors() {
        val answer = parseSignalMessage("""{"type":"answer","sdp":"v=0\r\n"}""") as SignalMessage.Answer
        assertEquals("v=0\r\n", answer.sdp)

        val ice = parseSignalMessage(
            """{"type":"ice","candidate":{"candidate":"candidate:1 1 udp 2122 10.0.0.2 5000 typ host","sdpMid":"0","sdpMLineIndex":0}}"""
        ) as SignalMessage.Ice
        assertEquals("0", ice.candidate.sdpMid)
        assertEquals(0, ice.candidate.sdpMLineIndex)

        val streaming = parseSignalMessage(
            """{"type":"stream_state","state":"streaming","width":1920,"height":1080,"fps":30,"encoder":"NVIDIA H.264","hardware":true}"""
        ) as SignalMessage.StreamState
        assertEquals("streaming", streaming.state)
        assertEquals(1920, streaming.width)
        assertEquals(30, streaming.fps)
        assertEquals("NVIDIA H.264", streaming.encoder)

        val error = parseSignalMessage("""{"type":"error","code":"busy","message":"m"}""") as SignalMessage.Error
        assertEquals("busy", error.code)

        val left = parseSignalMessage("""{"type":"peer_left","reason":"viewer_left"}""") as SignalMessage.PeerLeft
        assertEquals("viewer_left", left.reason)

        assertTrue(parseSignalMessage("""{"type":"ready","computerId":"c"}""") is SignalMessage.Unknown)
        assertNull(parseSignalMessage("not json"))
        assertTrue(parseSignalMessage("""{"type":"answer"}""") is SignalMessage.Unknown)
    }

    @Test
    fun friendlyErrorsAndReconnectBackoff() {
        assertEquals(FRIENDLY_HOST_OFFLINE, friendlySignalingError("host_offline", "raw"))
        assertEquals(FRIENDLY_BUSY, friendlySignalingError("busy", null))
        assertEquals(FRIENDLY_SESSION_EXPIRED, friendlySignalingError("access_token_expired", null))
        assertEquals("custom", friendlySignalingError("webrtc_failed", "custom"))
        assertEquals(FRIENDLY_GENERIC_CONNECT_ERROR, friendlySignalingError("weird", null))

        assertEquals(500L, reconnectDelayMs(1))
        assertEquals(1000L, reconnectDelayMs(2))
        assertEquals(2000L, reconnectDelayMs(3))
        assertEquals(4000L, reconnectDelayMs(4))
        assertEquals(8000L, reconnectDelayMs(5))
        assertEquals(8000L, reconnectDelayMs(6))
        assertEquals(500L, reconnectDelayMs(0))
    }

    @Test
    fun statsTrackerComputesBitrateFpsAndDimensions() {
        val tracker = StreamStatsTracker()
        val first = tracker.onSample(
            bytesReceived = 10_000,
            framesPerSecond = 29.6,
            roundTripTimeMs = null,
            jitterMs = 12.4,
            timeMs = 1_000,
            frameWidth = 1920,
            frameHeight = 1080
        )
        assertNull(first.bitrateKbps)
        assertEquals(30, first.fps)
        assertNull(first.pingMs)
        assertEquals(12, first.jitterMs)
        assertEquals(1920, first.videoWidth)
        assertEquals(1080, first.videoHeight)

        val second = tracker.onSample(
            bytesReceived = 110_000,
            framesPerSecond = 30.0,
            roundTripTimeMs = 41.0,
            jitterMs = 1.0,
            timeMs = 2_000
        )
        // 100 000 байт за 1 с = 800 кбит/с.
        assertEquals(800, second.bitrateKbps)
        assertEquals(41, second.pingMs)
        assertNull(second.videoWidth)

        assertEquals("30 FPS · 800 Кбит/с · 41 мс", formatStreamStats(second))
        assertEquals("1.5 Мбит/с", formatBitrate(1500))
    }

    @Test
    fun aspectFitTouchMappingRespectsLetterbox() {
        // Горизонтальное видео 16:9 в высоком экране 1000x2000: полосы сверху и снизу.
        val rect = aspectFitRect(1000f, 2000f, 1920, 1080)
        assertEquals(0f, rect.left, 0.01f)
        assertEquals(1000f, rect.width, 0.01f)
        assertEquals(562.5f, rect.height, 0.1f)
        assertEquals((2000f - 562.5f) / 2f, rect.top, 0.1f)

        // Касание чёрной полосы не должно попадать на рабочий стол.
        assertNull(mapTouchToNormalized(500f, 100f, 1000f, 2000f, 1920, 1080))
        assertNull(mapTouchToNormalized(500f, 1950f, 1000f, 2000f, 1920, 1080))

        val center = mapTouchToNormalized(500f, 1000f, 1000f, 2000f, 1920, 1080)
        assertNotNull(center)
        assertEquals(0.5f, center!!.x, 0.001f)
        assertEquals(0.5f, center.y, 0.001f)

        val topLeft = mapTouchToNormalized(0f, rect.top, 1000f, 2000f, 1920, 1080)!!
        assertEquals(0f, topLeft.x, 0.001f)
        assertEquals(0f, topLeft.y, 0.001f)

        val bottomRight = mapTouchToNormalized(1000f, rect.top + rect.height, 1000f, 2000f, 1920, 1080)!!
        assertEquals(1f, bottomRight.x, 0.001f)
        assertEquals(1f, bottomRight.y, 0.001f)

        // Обратное преобразование для курсора.
        val view = mapNormalizedToView(NormalizedPoint(0.5f, 0.5f), 1000f, 2000f, 1920, 1080)!!
        assertEquals(500f, view.x, 0.01f)
        assertEquals(1000f, view.y, 0.01f)
    }

    @Test
    fun aspectFitMappingWithUnknownVideoSizeUsesWholeView() {
        val point = mapTouchToNormalized(250f, 500f, 1000f, 1000f, null, null)!!
        assertEquals(0.25f, point.x, 0.001f)
        assertEquals(0.5f, point.y, 0.001f)
        assertNull(mapTouchToNormalized(250f, 500f, 0f, 1000f, null, null))
        // Широкий экран 2000x1000 и видео 4:3: полосы слева и справа.
        assertNull(mapTouchToNormalized(100f, 500f, 2000f, 1000f, 640, 480))
        val inside = mapTouchToNormalized(1000f, 500f, 2000f, 1000f, 640, 480)!!
        assertEquals(0.5f, inside.x, 0.001f)
        assertEquals(0.5f, inside.y, 0.001f)
    }

    @Test
    fun controlMessagesAreValidHostJson() {
        val move = Json.parseToJsonElement(controlMouseMove(0.5f, 1.5f)).jsonObject
        assertEquals("mouse_move", move["type"]?.jsonPrimitive?.content)
        assertEquals(0.5, move["x"]!!.jsonPrimitive.content.toDouble(), 0.0001)
        assertEquals(1.0, move["y"]!!.jsonPrimitive.content.toDouble(), 0.0001)

        val relative = Json.parseToJsonElement(controlMouseMoveBy(0.0123f, -0.0456f)).jsonObject
        assertEquals("mouse_move_relative", relative["type"]?.jsonPrimitive?.content)
        assertEquals(0.0123, relative["dx"]!!.jsonPrimitive.content.toDouble(), 0.0001)
        assertEquals(-0.0456, relative["dy"]!!.jsonPrimitive.content.toDouble(), 0.0001)
        assertEquals(
            0.0,
            Json.parseToJsonElement(controlMouseMoveBy(Float.NaN, Float.POSITIVE_INFINITY))
                .jsonObject["dx"]!!.jsonPrimitive.content.toDouble(),
            0.0
        )

        val tap = Json.parseToJsonElement(controlMouseButton("left", "tap", 0.25f, 0.75f)).jsonObject
        assertEquals("mouse_button", tap["type"]?.jsonPrimitive?.content)
        assertEquals("left", tap["button"]?.jsonPrimitive?.content)
        assertEquals("tap", tap["action"]?.jsonPrimitive?.content)
        assertEquals(0.25, tap["x"]!!.jsonPrimitive.content.toDouble(), 0.0001)

        val drag = Json.parseToJsonElement(controlMouseButton("left", "down")).jsonObject
        assertNull(drag["x"])
        assertNull(drag["y"])

        val wheel = Json.parseToJsonElement(controlMouseWheel(-2.5f)).jsonObject
        assertEquals(-2.5, wheel["delta"]!!.jsonPrimitive.content.toDouble(), 0.0001)
        assertEquals(60.0, Json.parseToJsonElement(controlMouseWheel(500f)).jsonObject["delta"]!!.jsonPrimitive.content.toDouble(), 0.0001)

        val key = Json.parseToJsonElement(controlKey(VK_ESCAPE)).jsonObject
        assertEquals("key", key["type"]?.jsonPrimitive?.content)
        assertEquals("27", key["vk"]?.jsonPrimitive?.content)
        assertEquals("tap", key["action"]?.jsonPrimitive?.content)

        val text = Json.parseToJsonElement(controlText("Привет")).jsonObject
        assertEquals("Привет", text["text"]?.jsonPrimitive?.content)

        assertNull(mapTouchToNormalized(Float.NaN, 0f, 100f, 100f, 1920, 1080))
        assertNull(mapTouchToNormalized(0f, Float.POSITIVE_INFINITY, 100f, 100f, 1920, 1080))
    }

    @Test
    fun textInputDiffUsesBackspaceTextAndEnterForNewlines() {
        assertEquals(emptyList<String>(), textInputCommands("abc", "abc"))

        assertEquals(listOf(controlText("d")), textInputCommands("abc", "abcd"))

        assertEquals(
            listOf(controlKey(VK_BACK), controlKey(VK_BACK), controlText("XY")),
            textInputCommands("abc", "aXY")
        )

        assertEquals(
            listOf(
                controlText("cmd"),
                controlKey(VK_RETURN),
                controlText("dir"),
                controlKey(VK_RETURN)
            ),
            textInputCommands("", "cmd\ndir\n")
        )

        // Суррогатная пара не разрезается при ограничении длины.
        val emoji = "\uD83D\uDE00"
        val longText = emoji.repeat(400)
        val commands = textInputCommands("", longText)
        assertEquals(1, commands.size)
        val sent = Json.parseToJsonElement(commands[0]).jsonObject["text"]!!.jsonPrimitive.content
        assertEquals(MAX_CONTROL_TEXT_UNITS, sent.length)
        assertTrue(sent.isNotEmpty())
        assertTrue(sent.last().isLowSurrogate())
    }

    @Test
    fun wheelAccumulatorProducesWholeNotchesAndKeepsRemainder() {
        val accumulator = WheelAccumulator(stepPx = 50f)
        assertEquals(0, accumulator.add(20f))
        assertEquals(0, accumulator.add(20f))
        // 40 + 30 = 70 → один щелчок, остаток 20.
        assertEquals(1, accumulator.add(30f))
        assertEquals(0, accumulator.add(10f))
        assertEquals(1, accumulator.add(40f))
        // Вверх: отрицательное смещение.
        assertEquals(-1, accumulator.add(-80f))
        assertEquals(0, accumulator.add(Float.NaN))
    }
}

class RouteOrderTest {
    @Test
    fun expiresAndRespectsNetworkAddressChanges() {
        val a = java.net.InetAddress.getByName("192.0.2.1")
        val b = java.net.InetAddress.getByName("192.0.2.2")
        val routes = RouteOrder()
        routes.remember(b, 1)
        assertEquals(listOf(b, a), routes.order(listOf(a, b), 2))
        assertEquals(listOf(a), routes.order(listOf(a), 3))
        assertEquals(listOf(a, b), routes.order(listOf(a, b), 50_000_000_000L))
        routes.remember(null, 0)
        assertEquals(listOf(a, b), routes.order(listOf(a, b), 4))
    }
}

class InvalidCertificateTest {
    @Test
    fun untrustedServerNeverReceivesPost() {
        val cert = okhttp3.tls.HeldCertificate.Builder()
            .addSubjectAlternativeName("localhost").build()
        val credentials = okhttp3.tls.HandshakeCertificates.Builder()
            .heldCertificate(cert).build()
        okhttp3.mockwebserver.MockWebServer().use { server ->
            server.useHttps(credentials.sslSocketFactory(), false)
            server.start()
            val transport = HttpTransport(server.url("/").toString())
            val request = okhttp3.Request.Builder().url(transport.url("/pairing"))
                .post(okhttp3.RequestBody.create(null, byteArrayOf(1))).build()
            org.junit.Assert.assertThrows(java.io.IOException::class.java) {
                transport.execute(request)
            }
            assertEquals(0, server.requestCount)
        }
    }
}
