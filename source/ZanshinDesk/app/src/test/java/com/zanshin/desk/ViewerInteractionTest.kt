package com.zanshin.desk

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.boolean
import kotlinx.serialization.json.int
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ViewerInteractionTest {

    private fun engine(palmSizePx: Float = Float.MAX_VALUE) = RemoteGestureEngine(
        GestureConfig(
            tapSlopPx = 10f,
            longPressMs = 450L,
            palmSizePx = palmSizePx,
            pinchSlopPx = 12f,
            wheelStepPx = 48f,
            cursorGain = 1f
        )
    )

    private fun pointer(id: Int, x: Float, y: Float, size: Float = 0f) =
        GesturePointer(id, x, y, size)

    private fun RemoteGestureEngine.move(
        pointers: List<GesturePointer>,
        timeMs: Long,
        control: Boolean = true,
        mode: TouchMode = TouchMode.Direct,
        zoomed: Boolean = false
    ) = update(pointers, timeMs, control, mode, panX = zoomed, panY = zoomed)

    @Test
    fun streamSettingsJsonMatchesHostProtocol() {
        val auto = StreamSettings(
            fps = 60,
            quality = StreamQuality.Quality,
            resolution = StreamResolution.Hd,
            autoBitrate = true,
            manualBitrateMbps = 12
        )
        val autoObj = Json.parseToJsonElement(streamSettingsJson(auto)).jsonObject
        assertEquals("settings", autoObj["type"]?.jsonPrimitive?.content)
        assertEquals(60, autoObj["fps"]?.jsonPrimitive?.int)
        assertEquals(0, autoObj["bitrate_kbps"]?.jsonPrimitive?.int)
        assertEquals(1280, autoObj["max_width"]?.jsonPrimitive?.int)
        assertEquals(720, autoObj["max_height"]?.jsonPrimitive?.int)
        assertEquals(true, autoObj["prefer_quality"]?.jsonPrimitive?.boolean)

        val manual = auto.copy(
            fps = 30,
            quality = StreamQuality.Speed,
            resolution = StreamResolution.Native,
            autoBitrate = false,
            manualBitrateMbps = 17
        )
        val manualObj = Json.parseToJsonElement(streamSettingsJson(manual)).jsonObject
        assertEquals(30, manualObj["fps"]?.jsonPrimitive?.int)
        assertEquals(17_000, manualObj["bitrate_kbps"]?.jsonPrimitive?.int)
        assertEquals(0, manualObj["max_width"]?.jsonPrimitive?.int)
        assertEquals(0, manualObj["max_height"]?.jsonPrimitive?.int)
        assertFalse(manualObj["prefer_quality"]?.jsonPrimitive?.boolean ?: true)

        // Out-of-range values are clamped before sending.
        val clamped = StreamSettings(
            fps = 500,
            manualBitrateMbps = 999,
            autoBitrate = false
        ).normalized()
        assertEquals(120, clamped.fps)
        assertEquals(50, clamped.manualBitrateMbps)

        // fps=0 means Auto and must survive normalization/serialization.
        val autoFps = StreamSettings(fps = 0).normalized()
        assertEquals(0, autoFps.fps)
        val autoFpsObj = Json.parseToJsonElement(streamSettingsJson(autoFps)).jsonObject
        assertEquals(0, autoFpsObj["fps"]?.jsonPrimitive?.int)

        // Custom resolution serializes its own dimensions (odd values rounded even).
        val custom = StreamSettings(
            resolution = StreamResolution.Custom,
            customWidth = 1441,
            customHeight = 901
        ).normalized()
        val customObj = Json.parseToJsonElement(streamSettingsJson(custom)).jsonObject
        assertEquals(1440, customObj["max_width"]?.jsonPrimitive?.int)
        assertEquals(900, customObj["max_height"]?.jsonPrimitive?.int)

        // All explicitly offered resolution/FPS entries are protocol-compatible.
        for (resolution in StreamResolution.values()) {
            assertNotNull(streamSettingsJson(StreamSettings(resolution = resolution)))
        }
        for (fps in listOf(0, 30, 60, 90, 120)) {
            assertEquals(fps, StreamSettings(fps = fps).normalized().fps)
        }
    }

    @Test
    fun parsesHostStreamStatsSignal() {
        val message = parseSignalMessage(
            """{"type":"stream_stats","capture_fps":59.9,"encode_fps":58.2,"bitrate_kbps":9000,"dropped":3}"""
        ) as SignalMessage.StreamStats
        assertEquals(59.9f, message.captureFps ?: 0f, 0.01f)
        assertEquals(58.2f, message.encodeFps ?: 0f, 0.01f)
        assertEquals(9000, message.bitrateKbps)
        assertEquals(3L, message.dropped)
    }

    @Test
    fun renderFpsTrackerCountsRendererCallbacks() {
        val tracker = RenderFpsTracker()
        tracker.onFrame(1_000)
        assertNull(tracker.fps(1_200))
        for (i in 1..29) tracker.onFrame(1_000 + i * 33L)
        val fps = tracker.fps(1_990)
        assertNotNull(fps)
        assertTrue(fps!! in 25..32)
    }

    @Test
    fun displayModesMapTouchScaleAndPanCorrectly() {
        // 16:9 desktop in 1000x1000 portrait view.
        val fit = displayContentRect(1000f, 1000f, 1920, 1080, DisplayMode.Fit)
        assertEquals(1000f, fit.width, 0.01f)
        assertEquals(562.5f, fit.height, 0.01f)
        val fitScale = displayBaseScale(1000f, 1000f, 1920, 1080, DisplayMode.Fit)
        assertEquals(1f, fitScale.x, 0.001f)
        assertEquals(1f, fitScale.y, 0.001f)

        // Portrait view: Fill crops the sides of a landscape desktop.
        val fill = displayContentRect(1000f, 1000f, 1920, 1080, DisplayMode.Fill)
        assertEquals(1777.78f, fill.width, 0.01f)
        assertEquals(1000f, fill.height, 0.01f)
        val fillScale = displayBaseScale(1000f, 1000f, 1920, 1080, DisplayMode.Fill)
        assertEquals(1777.78f / 1000f, fillScale.x, 0.001f)
        assertEquals(1000f / 562.5f, fillScale.y, 0.001f)

        val stretch = displayContentRect(1000f, 1000f, 1920, 1080, DisplayMode.Stretch)
        assertEquals(1000f, stretch.width, 0.01f)
        assertEquals(1000f, stretch.height, 0.01f)
        val stretchScale = displayBaseScale(1000f, 1000f, 1920, 1080, DisplayMode.Stretch)
        assertEquals(1f, stretchScale.x, 0.001f)
        assertEquals(1000f / 562.5f, stretchScale.y, 0.001f)

        // Fit rejects letterbox bars; Fill maps the cropped central band.
        assertNull(
            mapTouchToNormalizedWithViewport(
                500f, 10f, 1000f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Fit
            )
        )
        val fillSide = mapTouchToNormalizedWithViewport(
            10f, 500f, 1000f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Fill
        )
        assertNotNull(fillSide)
        assertTrue(fillSide!!.x > 0.19f && fillSide.x < 0.25f)
        assertEquals(0.5f, fillSide.y, 0.01f)

        // Landscape-ish view (2400x1000): Fill overflows vertically.
        val fillLand = displayContentRect(2400f, 1000f, 1920, 1080, DisplayMode.Fill)
        assertEquals(2400f, fillLand.width, 0.01f)
        assertEquals(1350f, fillLand.height, 0.01f)
        val fillTop = mapTouchToNormalizedWithViewport(
            1200f, 10f, 2400f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Fill
        )
        assertNotNull(fillTop)
        assertEquals(0.5f, fillTop!!.x, 0.01f)
        assertTrue(fillTop.y > 0.10f && fillTop.y < 0.16f)

        // Fill at 1x can pan vertically on that viewport; Fit at 1x cannot pan.
        val axesFill = viewportPanAxes(
            ViewportTransform(), 2400f, 1000f, 1920, 1080, DisplayMode.Fill
        )
        assertFalse(axesFill.x)
        assertTrue(axesFill.y)
        val pannedFill = panViewport(
            ViewportTransform(), 0f, 500f, 2400f, 1000f, 1920, 1080, DisplayMode.Fill
        )
        assertEquals(175f, pannedFill.offsetY, 0.01f)
        val axesFit = viewportPanAxes(
            ViewportTransform(), 2400f, 1000f, 1920, 1080, DisplayMode.Fit
        )
        assertFalse(axesFit.x)
        assertFalse(axesFit.y)

        // Stretch uses the whole view, maps corners to normalized corners.
        val stretchPoint = mapTouchToNormalizedWithViewport(
            0f, 0f, 1000f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Stretch
        )
        assertNotNull(stretchPoint)
        assertEquals(0f, stretchPoint!!.x, 0.001f)
        assertEquals(0f, stretchPoint.y, 0.001f)
    }

    @Test
    fun displayViewportRectMatchesDisplayModesZoomAndPan() {
        // 16:9 desktop in a 2400x1000 landscape view: Fit is pillarboxed.
        val fit = displayViewportRect(
            2400f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Fit
        )
        assertEquals(1000f * 16f / 9f, fit.width, 0.01f)
        assertEquals(1000f, fit.height, 0.01f)
        assertEquals((2400f - fit.width) / 2f, fit.left, 0.01f)
        assertEquals(0f, fit.top, 0.01f)

        // Fill overflows the view vertically and is centered.
        val fill = displayViewportRect(
            2400f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Fill
        )
        assertEquals(2400f, fill.width, 0.01f)
        assertEquals(1350f, fill.height, 0.01f)
        assertEquals(0f, fill.left, 0.01f)
        assertEquals(-175f, fill.top, 0.01f)

        // Stretch maps the whole frame onto the whole view.
        val stretch = displayViewportRect(
            2400f, 1000f, 1920, 1080, ViewportTransform(), DisplayMode.Stretch
        )
        assertEquals(0f, stretch.left, 0.01f)
        assertEquals(0f, stretch.top, 0.01f)
        assertEquals(2400f, stretch.width, 0.01f)
        assertEquals(1000f, stretch.height, 0.01f)

        // Zoom/pan scales around the view center and shifts by the viewport offset.
        val zoomed = displayViewportRect(
            2400f, 1000f, 1920, 1080,
            ViewportTransform(scale = 2f, offsetX = 100f, offsetY = -50f),
            DisplayMode.Fit
        )
        assertEquals(fit.width * 2f, zoomed.width, 0.01f)
        assertEquals(fit.height * 2f, zoomed.height, 0.01f)
        assertEquals(1200f + 100f - fit.width, zoomed.left, 0.01f)
        assertEquals(500f - 50f - fit.height, zoomed.top, 0.01f)

        // The laid-out rect corners map back to normalized desktop corners.
        val topLeft = mapTouchToNormalizedWithViewport(
            zoomed.left, zoomed.top, 2400f, 1000f, 1920, 1080,
            ViewportTransform(scale = 2f, offsetX = 100f, offsetY = -50f),
            DisplayMode.Fit
        )
        assertNotNull(topLeft)
        assertEquals(0f, topLeft!!.x, 0.001f)
        assertEquals(0f, topLeft.y, 0.001f)
    }

    @Test
    fun parsesHardwareAndTargetBitrateInStreamState() {
        val message = parseSignalMessage(
            """{"type":"stream_state","state":"streaming","width":1920,"height":1080,"fps":60,"bitrate_kbps":9000,"encoder":"NVENC H.264","hardware":true}"""
        ) as SignalMessage.StreamState
        assertEquals(60, message.fps)
        assertEquals(9000, message.bitrateKbps)
        assertEquals("NVENC H.264", message.encoder)
        assertEquals(true, message.hardware)
    }

    @Test
    fun statsTrackerUsesFramesDecodedWhenReportedFpsIsMissing() {
        val tracker = StreamStatsTracker()
        val first = tracker.onSample(
            bytesReceived = 10_000,
            framesPerSecond = null,
            roundTripTimeMs = null,
            jitterMs = 7.4,
            timeMs = 1_000,
            frameWidth = 1920,
            frameHeight = 1080,
            framesDecoded = 1_000,
            framesDropped = 2,
            packetsLost = 3,
            codec = "H264"
        )
        assertNull(first.fps)
        assertEquals(7, first.jitterMs)
        assertEquals(1_000L, first.framesDecoded)
        assertEquals(2L, first.framesDropped)
        assertEquals(3L, first.packetsLost)
        assertEquals("H264", first.codec)

        val second = tracker.onSample(
            bytesReceived = 110_000,
            framesPerSecond = null,
            roundTripTimeMs = 31.0,
            jitterMs = null,
            timeMs = 2_000,
            framesDecoded = 1_059,
            framesDropped = 4
        )
        assertEquals(59, second.fps)
        assertEquals(800, second.bitrateKbps)
        assertEquals(31, second.pingMs)
        assertEquals(4L, second.framesDropped)
    }

    @Test
    fun viewportZoomsAroundFocusPansAndClamps() {
        // Base 16:9 video in a 1000x1000 view: fitted rect 1000x562.5.
        val zoomed = zoomViewport(
            ViewportTransform(),
            factor = 2f,
            focusX = 250f,
            focusY = 500f,
            viewWidth = 1000f,
            viewHeight = 1000f,
            videoWidth = 1920,
            videoHeight = 1080
        )
        assertEquals(2f, zoomed.scale, 0.001f)
        // Focus point should still map to the same normalized position before/after.
        val before = mapTouchToNormalizedWithViewport(250f, 500f, 1000f, 1000f, 1920, 1080, ViewportTransform())
        val after = mapTouchToNormalizedWithViewport(250f, 500f, 1000f, 1000f, 1920, 1080, zoomed)
        assertNotNull(before)
        assertNotNull(after)
        assertEquals(before!!.x, after!!.x, 0.002f)
        assertEquals(before.y, after.y, 0.002f)

        val panned = panViewport(zoomed, 5000f, 5000f, 1000f, 1000f, 1920, 1080)
        // Vertical max offset: (562.5*2 - 1000)/2 = 62.5; horizontal max = 500.
        assertEquals(500f, panned.offsetX, 0.01f)
        assertEquals(62.5f, panned.offsetY, 0.01f)

        // Touch outside the fitted video is rejected at 1x (letterbox bars).
        assertNull(mapTouchToNormalizedWithViewport(500f, 10f, 1000f, 1000f, 1920, 1080, ViewportTransform()))
        // When zoomed the video fills the touched area (no black letterbox gap).
        assertNotNull(mapTouchToNormalizedWithViewport(500f, 10f, 1000f, 1000f, 1920, 1080, zoomed))
        // 1x viewport always clamps offsets to zero.
        val scaledDown = clampViewport(ViewportTransform(1f, 200f, 100f), 1000f, 1000f, 1920, 1080)
        assertEquals(ViewportTransform(1f, 0f, 0f), scaledDown)

        val delta = cursorDeltaToNormalized(100f, 50f, 1000f, 1000f, 1920, 1080, zoomed)!!
        assertEquals(100f / 2000f, delta.x, 0.0001f)
        assertEquals(50f / 1125f, delta.y, 0.0001f)
    }

    @Test
    fun directTapClicksAndDragDoesNot() {
        val machine = engine()
        assertEquals(emptyList<GestureEffect>(), machine.move(listOf(pointer(1, 100f, 100f)), 0))
        assertEquals(emptyList<GestureEffect>(), machine.move(listOf(pointer(1, 104f, 103f)), 50))
        val up = machine.move(emptyList(), 120)
        assertEquals(listOf<GestureEffect>(GestureEffect.Tap(100f, 100f, "left")), up)

        machine.move(listOf(pointer(1, 100f, 100f)), 0)
        machine.move(listOf(pointer(1, 140f, 100f)), 30)
        val dragUp = machine.move(emptyList(), 80)
        assertTrue("drag must not produce a click", dragUp.isEmpty())
    }

    @Test
    fun cursorModeMovesRelativelyWithoutJumpingAndTapsInPlace() {
        val machine = engine()
        // Touchdown only anchors the touchpad swipe: no absolute cursor jump.
        assertTrue(machine.move(listOf(pointer(1, 100f, 100f)), 0, mode = TouchMode.Cursor).isEmpty())
        // Motion within touch slop is not sent yet.
        assertTrue(machine.move(listOf(pointer(1, 104f, 103f)), 20, mode = TouchMode.Cursor).isEmpty())
        // Crossing slop sends travel from the anchor point, not absolute coordinates.
        assertEquals(
            listOf<GestureEffect>(GestureEffect.PointerMoveBy(30f, 15f)),
            machine.move(listOf(pointer(1, 130f, 115f)), 30, mode = TouchMode.Cursor)
        )
        // Further movement is incremental so total travel stays 1:1 with the finger.
        assertEquals(
            listOf<GestureEffect>(GestureEffect.PointerMoveBy(10f, -5f)),
            machine.move(listOf(pointer(1, 140f, 110f)), 45, mode = TouchMode.Cursor)
        )
        assertTrue(machine.move(emptyList(), 80, mode = TouchMode.Cursor).isEmpty())

        // A separate tap does not move the cursor; it clicks at its current spot.
        assertTrue(machine.move(listOf(pointer(2, 300f, 300f)), 100, mode = TouchMode.Cursor).isEmpty())
        assertEquals(
            listOf<GestureEffect>(GestureEffect.Tap(300f, 300f, "left")),
            machine.move(emptyList(), 150, mode = TouchMode.Cursor)
        )
    }

    @Test
    fun longPressInTouchModeRightClicksAndInCursorModeStartsDrag() {
        val machine = engine()
        machine.move(listOf(pointer(1, 200f, 220f)), 0)
        assertTrue(machine.onLongPress(300).isEmpty())
        assertEquals(
            listOf<GestureEffect>(GestureEffect.Tap(200f, 220f, "right")),
            machine.onLongPress(450)
        )
        assertTrue(machine.onLongPress(500).isEmpty())
        assertTrue(machine.move(emptyList(), 550).isEmpty())

        // Cursor mode: long press holds the left button; moving drags, release
        // releases the button exactly once (an immediate release is a click,
        // not a right click).
        machine.move(listOf(pointer(2, 200f, 220f)), 1000, mode = TouchMode.Cursor)
        assertEquals(
            listOf<GestureEffect>(GestureEffect.ButtonDown(200f, 220f, "left")),
            machine.onLongPress(1460)
        )
        assertEquals(
            listOf<GestureEffect>(GestureEffect.PointerMoveBy(60f, 30f)),
            machine.move(listOf(pointer(2, 260f, 250f)), 1500, mode = TouchMode.Cursor)
        )
        assertEquals(
            listOf<GestureEffect>(GestureEffect.ButtonUp("left")),
            machine.move(emptyList(), 1550, mode = TouchMode.Cursor)
        )
        assertTrue(machine.move(emptyList(), 1560, mode = TouchMode.Cursor).isEmpty())
    }

    @Test
    fun secondFingerCancelsPendingTapAndNeverClicks() {
        val machine = engine()
        machine.move(listOf(pointer(1, 100f, 100f)), 0)
        machine.move(listOf(pointer(1, 102f, 101f), pointer(2, 400f, 400f)), 30)
        assertTrue(machine.move(listOf(pointer(1, 103f, 102f), pointer(2, 401f, 401f)), 60).isEmpty())
        // Lift one finger, move it, lift the last: still no click.
        assertTrue(machine.move(listOf(pointer(2, 401f, 401f)), 90).isEmpty())
        assertTrue(machine.move(listOf(pointer(2, 420f, 430f)), 120).isEmpty())
        assertTrue(machine.move(emptyList(), 160).isEmpty())
    }

    @Test
    fun twoFingerDragAtOneXScrollsWheel() {
        val machine = engine()
        machine.move(
            listOf(pointer(1, 100f, 500f), pointer(2, 300f, 500f)),
            0
        )
        // Move both fingers down by 30 px: no notch yet, no click.
        assertTrue(
            machine.move(
                listOf(pointer(1, 100f, 530f), pointer(2, 300f, 530f)),
                20
            ).isEmpty()
        )
        val scroll = machine.move(
            listOf(pointer(1, 100f, 580f), pointer(2, 300f, 580f)),
            40
        )
        assertTrue(scroll.isNotEmpty())
        assertTrue(scroll.all { it is GestureEffect.Wheel })
        assertEquals(1, (scroll.last() as GestureEffect.Wheel).notches)
        assertTrue(machine.move(listOf(pointer(1, 100f, 580f)), 60).isEmpty())
        assertTrue(machine.move(emptyList(), 80).isEmpty())
    }

    @Test
    fun pinchZoomsAndPansWithoutWheel() {
        val machine = engine()
        machine.move(
            listOf(pointer(1, 400f, 500f), pointer(2, 600f, 500f)),
            0,
            zoomed = true
        )
        val effects = machine.move(
            listOf(pointer(1, 350f, 520f), pointer(2, 650f, 520f)),
            30,
            zoomed = true
        )
        assertTrue(effects.any { it is GestureEffect.Zoom })
        assertTrue(effects.any { it is GestureEffect.Pan })
        assertTrue(effects.none { it is GestureEffect.Wheel })
        val zoom = effects.filterIsInstance<GestureEffect.Zoom>().first()
        assertTrue(zoom.factor > 1f)
        val allPan = effects.filterIsInstance<GestureEffect.Pan>().sumOf { it.dy.toDouble() }
        assertEquals(20.0, allPan, 0.01)
        // Releasing the pinch must not click.
        assertTrue(machine.move(emptyList(), 100).isEmpty())
    }

    @Test
    fun zoomedTwoFingerDragPansViewport() {
        val machine = engine()
        machine.move(
            listOf(pointer(1, 100f, 500f), pointer(2, 300f, 500f)),
            0,
            zoomed = true
        )
        val effects = machine.move(
            listOf(pointer(1, 120f, 540f), pointer(2, 320f, 540f)),
            30,
            zoomed = true
        )
        assertEquals(listOf<GestureEffect>(GestureEffect.Pan(20f, 40f)), effects)
    }

    @Test
    fun threeFingerTapIsMiddleClickButMovementCancelsIt() {
        val machine = engine()
        machine.move(
            listOf(pointer(1, 100f, 100f), pointer(2, 200f, 100f), pointer(3, 150f, 200f)),
            0
        )
        // Stick one finger up first, then the rest.
        assertTrue(machine.move(listOf(pointer(2, 200f, 100f), pointer(3, 150f, 200f)), 40).isEmpty())
        assertTrue(machine.move(listOf(pointer(3, 150f, 200f)), 60).isEmpty())
        val middle = machine.move(emptyList(), 80)
        assertEquals(1, middle.size)
        val tap = middle.single() as GestureEffect.Tap
        assertEquals("middle", tap.button)
        assertEquals(150f, tap.x, 0.01f)
        assertEquals(400f / 3f, tap.y, 0.01f)

        machine.move(
            listOf(pointer(1, 100f, 100f), pointer(2, 200f, 100f), pointer(3, 150f, 200f)),
            0
        )
        val moved = machine.move(
            listOf(pointer(1, 100f, 180f), pointer(2, 200f, 180f), pointer(3, 150f, 280f)),
            20
        )
        assertTrue(moved.isNotEmpty())
        assertTrue(machine.move(emptyList(), 50).isEmpty())
    }

    @Test
    fun twoFingerTapIsRightClickAtCentroid() {
        val machine = engine()
        machine.move(
            listOf(pointer(1, 100f, 300f), pointer(2, 500f, 300f)),
            0,
            mode = TouchMode.Cursor
        )
        assertTrue(machine.move(listOf(pointer(2, 500f, 300f)), 30, mode = TouchMode.Cursor).isEmpty())
        val click = machine.move(emptyList(), 60, mode = TouchMode.Cursor)
        assertEquals(listOf<GestureEffect>(GestureEffect.Tap(300f, 300f, "right")), click)
    }

    @Test
    fun twoFingerDragPansOnlyAvailableAxisInFillMode() {
        val machine = engine()
        machine.move(
            listOf(pointer(1, 100f, 400f), pointer(2, 300f, 400f)),
            0,
            zoomed = true
        )
        val effects = machine.move(
            listOf(pointer(1, 110f, 460f), pointer(2, 310f, 460f)),
            30,
            zoomed = true
        )
        assertEquals(listOf<GestureEffect>(GestureEffect.Pan(10f, 60f)), effects)
        assertTrue(machine.move(emptyList(), 70, zoomed = true).isEmpty())
    }

    @Test
    fun palmSizedTouchIsIgnoredWithoutBlockingFinger() {
        val machine = engine(palmSizePx = 40f)
        // Palm lands first: ignored.
        assertTrue(machine.move(listOf(pointer(1, 300f, 300f, size = 80f)), 0).isEmpty())
        // Finger taps elsewhere while palm is still resting.
        assertTrue(machine.move(listOf(pointer(1, 300f, 300f, 80f), pointer(2, 100f, 100f, 10f)), 20).isEmpty())
        assertEquals(
            listOf<GestureEffect>(GestureEffect.Tap(100f, 100f, "left")),
            machine.move(listOf(pointer(1, 300f, 300f, 80f)), 80)
        )
        // Lifting the palm emits nothing.
        assertTrue(machine.move(emptyList(), 100).isEmpty())
    }

    @Test
    fun noControlStillAllowsZoomedViewportPanButNoClick() {
        val machine = engine()
        machine.move(listOf(pointer(1, 100f, 100f)), 0, control = false, zoomed = true)
        val pan = machine.move(listOf(pointer(1, 130f, 140f)), 30, control = false, zoomed = true)
        assertEquals(listOf<GestureEffect>(GestureEffect.Pan(30f, 40f)), pan)
        assertTrue(machine.move(emptyList(), 60, control = false, zoomed = true).isEmpty())

        machine.move(listOf(pointer(2, 100f, 100f)), 100, control = false, zoomed = false)
        assertTrue(machine.move(listOf(pointer(2, 105f, 105f)), 110, control = false).isEmpty())
        assertTrue(machine.move(emptyList(), 140, control = false).isEmpty())
    }
}
