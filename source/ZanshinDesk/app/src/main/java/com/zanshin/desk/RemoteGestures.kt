package com.zanshin.desk

import kotlin.math.abs
import kotlin.math.hypot
import kotlin.math.max

/** One active pointer from an Android MotionEvent, stripped of framework types for JVM tests. */
data class GesturePointer(
    val id: Int,
    val x: Float,
    val y: Float,
    val size: Float = 0f
)

data class GestureConfig(
    val tapSlopPx: Float,
    val longPressMs: Long = 450L,
    val palmSizePx: Float = Float.MAX_VALUE,
    val pinchSlopPx: Float = 24f,
    val wheelStepPx: Float = 48f,
    val cursorGain: Float = 1f
)

sealed interface GestureEffect {
    /** Relative cursor motion in view pixels (cursor mode). */
    data class CursorMove(val dx: Float, val dy: Float) : GestureEffect

    /** Absolute click in view coordinates (touch/direct mode). */
    data class Tap(val x: Float, val y: Float, val button: String = "left") : GestureEffect

    /** Click at the current remote cursor position (cursor mode). */
    data class ClickAtCursor(val button: String = "left") : GestureEffect

    data class Wheel(val notches: Int) : GestureEffect

    data class Zoom(val factor: Float, val focusX: Float, val focusY: Float) : GestureEffect

    data class Pan(val dx: Float, val dy: Float) : GestureEffect
}

/**
 * Pure gesture state machine for the remote desktop overlay.
 *
 * Design rules:
 *  - a two-finger gesture never turns into a click (and cancels a pending
 *    single-finger tap immediately);
 *  - pinch zoom wins over two-finger pan/wheel; two-finger drag pans the zoomed
 *    viewport, and at 1x it scrolls the remote desktop wheel;
 *  - a single-finger drag in Cursor mode moves the remote cursor; in Direct
 *    mode it pans only a zoomed viewport, otherwise it is ignored (no clicks);
 *  - tap is emitted only on release if movement stayed under `tapSlopPx`;
 *  - long press emits a right click once and suppresses the following tap;
 *  - oversize palm touches are ignored from down to up without blocking other
 *    fingers;
 *  - lifting one finger from a multi-touch gesture never produces a stray
 *    click from the remaining finger.
 */
class RemoteGestureEngine(private val config: GestureConfig) {
    private enum class State { Idle, Pending, CursorDrag, ViewportPan, Blocked, Multi }

    private val active = LinkedHashMap<Int, GesturePointer>()
    private val ignored = HashSet<Int>()
    private var state = State.Idle

    private var startX = 0f
    private var startY = 0f
    private var singleStartTime = 0L
    private var lastSingleX = 0f
    private var lastSingleY = 0f
    private var gestureControl = false
    private var gestureTouchMode = TouchMode.Direct
    private var gestureCanPan = false
    private var longPressFired = false

    private var residual = false
    private var maxPointers = 0
    private var multiMoved = false
    private var multiStartTime = 0L
    private var multiStartCx = 0f
    private var multiStartCy = 0f
    private var lastCx = 0f
    private var lastCy = 0f
    private var lastDistance = 0f
    private var pinchInitialDistance = 0f
    private var pinching = false
    private var wheelAccum = 0f

    /**
     * Feeds the complete set of currently pressed pointers. `canPanViewport`
     * should be true when the video is already zoomed beyond 1x.
     */
    fun update(
        samples: List<GesturePointer>,
        nowMs: Long,
        controlEnabled: Boolean,
        touchMode: TouchMode,
        canPanViewport: Boolean
    ): List<GestureEffect> {
        val effects = ArrayList<GestureEffect>()
        val presentIds = HashSet<Int>(samples.size)
        for (sample in samples) presentIds.add(sample.id)
        ignored.retainAll(presentIds)

        val current = LinkedHashMap<Int, GesturePointer>()
        for (sample in samples) {
            if (sample.id in ignored) continue
            if (sample.id !in active && sample.size >= config.palmSizePx) {
                ignored.add(sample.id)
                continue
            }
            current[sample.id] = sample
        }

        val prevCount = active.size
        val newCount = current.size
        val newDown = current.keys.any { it !in active }
        val up = active.keys.any { it !in current }

        if (newCount == 0) {
            if (prevCount > 0) finishGesture(nowMs, effects)
            active.clear()
            state = State.Idle
            return effects
        }

        if (state != State.Multi) {
            if (newCount >= 2) {
                beginMulti(current.values, nowMs, controlEnabled, touchMode, canPanViewport)
                replaceActive(current)
                return effects
            }
            // Exactly one accepted pointer.
            val pointer = current.values.first()
            if (prevCount == 0 || active.keys.first() != pointer.id) {
                beginSingle(pointer, nowMs, controlEnabled, touchMode, canPanViewport)
                replaceActive(current)
                return effects
            }
            when (state) {
                State.Pending -> handlePendingMove(
                    pointer, controlEnabled, touchMode, canPanViewport, effects
                )

                State.CursorDrag -> {
                    val dx = (pointer.x - lastSingleX) * config.cursorGain
                    val dy = (pointer.y - lastSingleY) * config.cursorGain
                    if (dx != 0f || dy != 0f) effects.add(GestureEffect.CursorMove(dx, dy))
                }

                State.ViewportPan -> {
                    val dx = pointer.x - lastSingleX
                    val dy = pointer.y - lastSingleY
                    if (dx != 0f || dy != 0f) effects.add(GestureEffect.Pan(dx, dy))
                }

                State.Blocked -> Unit
                State.Idle, State.Multi -> Unit
            }
            lastSingleX = pointer.x
            lastSingleY = pointer.y
            replaceActive(current)
            return effects
        }

        // State.Multi: two or more fingers were down at some point.
        if (newCount == 1 && prevCount >= 2) {
            // One finger lifted; swallow it as a residual pan finger. It can
            // never become a click/tap.
            residual = true
            val pointer = current.values.first()
            lastSingleX = pointer.x
            lastSingleY = pointer.y
            lastCx = pointer.x
            lastCy = pointer.y
            lastDistance = 0f
            replaceActive(current)
            return effects
        }

        if (newDown || up) {
            // Finger count changed within a multi-touch gesture: re-anchor
            // geometry so centroid/distance do not jump.
            if (newCount >= 2) {
                residual = false
                maxPointers = max(maxPointers, newCount)
                resetMultiBaseline(current.values, resetGestureStart = true)
            } else {
                residual = true
                val pointer = current.values.first()
                lastSingleX = pointer.x
                lastSingleY = pointer.y
            }
            replaceActive(current)
            return effects
        }

        if (residual || newCount == 1) {
            val pointer = current.values.first()
            val dx = pointer.x - lastSingleX
            val dy = pointer.y - lastSingleY
            if (gestureCanPan || canPanViewport) {
                if (dx != 0f || dy != 0f) effects.add(GestureEffect.Pan(dx, dy))
            }
            lastSingleX = pointer.x
            lastSingleY = pointer.y
            replaceActive(current)
            return effects
        }

        handleMultiMove(current.values, effects)
        replaceActive(current)
        return effects
    }

    /**
     * Called by the UI timer after `longPressMs` when the same single finger is
     * still down. Returns a right click once if movement is still within slop.
     */
    fun onLongPress(nowMs: Long): List<GestureEffect> {
        if (state != State.Pending || longPressFired || !gestureControl) return emptyList()
        if (nowMs - singleStartTime < config.longPressMs) return emptyList()
        val moved = hypot(lastSingleX - startX, lastSingleY - startY)
        if (moved > config.tapSlopPx) return emptyList()
        longPressFired = true
        return if (gestureTouchMode == TouchMode.Direct) {
            listOf(GestureEffect.Tap(startX, startY, "right"))
        } else {
            listOf(GestureEffect.ClickAtCursor("right"))
        }
    }

    /** Drops the current gesture without emitting any tap or button action. */
    fun cancel() {
        active.clear()
        ignored.clear()
        state = State.Idle
        residual = false
        pinching = false
        wheelAccum = 0f
        longPressFired = false
    }

    private fun beginSingle(
        pointer: GesturePointer,
        nowMs: Long,
        controlEnabled: Boolean,
        touchMode: TouchMode,
        canPanViewport: Boolean
    ) {
        state = State.Pending
        startX = pointer.x
        startY = pointer.y
        singleStartTime = nowMs
        lastSingleX = pointer.x
        lastSingleY = pointer.y
        gestureControl = controlEnabled
        gestureTouchMode = touchMode
        gestureCanPan = canPanViewport
        longPressFired = false
        residual = false
        maxPointers = 1
        multiMoved = false
        pinching = false
        multiStartTime = nowMs
        wheelAccum = 0f
    }

    private fun handlePendingMove(
        pointer: GesturePointer,
        @Suppress("UNUSED_PARAMETER") controlEnabled: Boolean,
        @Suppress("UNUSED_PARAMETER") touchMode: TouchMode,
        @Suppress("UNUSED_PARAMETER") canPanViewport: Boolean,
        effects: MutableList<GestureEffect>
    ) {
        val moved = hypot(pointer.x - startX, pointer.y - startY)
        if (moved <= config.tapSlopPx && !longPressFired) return
        if (longPressFired) {
            state = State.Blocked
            return
        }
        if (gestureControl && gestureTouchMode == TouchMode.Cursor) {
            state = State.CursorDrag
            val dx = (pointer.x - lastSingleX) * config.cursorGain
            val dy = (pointer.y - lastSingleY) * config.cursorGain
            if (dx != 0f || dy != 0f) effects.add(GestureEffect.CursorMove(dx, dy))
        } else if (gestureCanPan) {
            state = State.ViewportPan
            val dx = pointer.x - lastSingleX
            val dy = pointer.y - lastSingleY
            if (dx != 0f || dy != 0f) effects.add(GestureEffect.Pan(dx, dy))
        } else {
            state = State.Blocked
        }
    }

    private fun beginMulti(
        pointers: Collection<GesturePointer>,
        nowMs: Long,
        controlEnabled: Boolean,
        touchMode: TouchMode,
        canPanViewport: Boolean
    ) {
        state = State.Multi
        residual = false
        multiMoved = false
        pinching = false
        wheelAccum = 0f
        longPressFired = false
        maxPointers = pointers.size
        multiStartTime = nowMs
        gestureControl = controlEnabled
        gestureTouchMode = touchMode
        gestureCanPan = canPanViewport
        resetMultiBaseline(pointers, resetGestureStart = true)
    }

    private fun resetMultiBaseline(
        pointers: Collection<GesturePointer>,
        resetGestureStart: Boolean
    ) {
        val cx = pointers.sumOf { it.x.toDouble() }.toFloat() / pointers.size
        val cy = pointers.sumOf { it.y.toDouble() }.toFloat() / pointers.size
        val distance = averageDistance(pointers, cx, cy)
        lastCx = cx
        lastCy = cy
        lastDistance = distance
        pinchInitialDistance = distance
        if (resetGestureStart) {
            multiStartCx = cx
            multiStartCy = cy
        }
    }

    private fun handleMultiMove(
        pointers: Collection<GesturePointer>,
        effects: MutableList<GestureEffect>
    ) {
        val cx = pointers.sumOf { it.x.toDouble() }.toFloat() / pointers.size
        val cy = pointers.sumOf { it.y.toDouble() }.toFloat() / pointers.size
        val distance = averageDistance(pointers, cx, cy)
        val dx = cx - lastCx
        val dy = cy - lastCy

        if (!pinching && pinchInitialDistance > 0f &&
            abs(distance - pinchInitialDistance) > config.pinchSlopPx
        ) {
            pinching = true
        }

        if (pinching) {
            val factor = if (lastDistance > 1f && distance > 1f) {
                (distance / lastDistance).coerceIn(0.5f, 2f)
            } else {
                1f
            }
            if (abs(factor - 1f) > 0.0005f) {
                effects.add(GestureEffect.Zoom(factor, cx, cy))
            }
            if (dx != 0f || dy != 0f) effects.add(GestureEffect.Pan(dx, dy))
            multiMoved = true
        } else if (gestureCanPan) {
            if (dx != 0f || dy != 0f) effects.add(GestureEffect.Pan(dx, dy))
            if (hypot(cx - multiStartCx, cy - multiStartCy) > config.tapSlopPx) {
                multiMoved = true
            }
        } else if (gestureControl) {
            wheelAccum += dy
            if (config.wheelStepPx > 0f) {
                val notches = (wheelAccum / config.wheelStepPx).toInt()
                if (notches != 0) {
                    wheelAccum -= notches * config.wheelStepPx
                    effects.add(GestureEffect.Wheel(notches))
                }
            }
            if (hypot(cx - multiStartCx, cy - multiStartCy) > config.tapSlopPx) {
                multiMoved = true
            }
        }

        lastCx = cx
        lastCy = cy
        lastDistance = distance
    }

    private fun finishGesture(nowMs: Long, effects: MutableList<GestureEffect>) {
        when (state) {
            State.Pending -> {
                if (gestureControl && !longPressFired) {
                    if (gestureTouchMode == TouchMode.Direct) {
                        effects.add(GestureEffect.Tap(startX, startY, "left"))
                    } else {
                        effects.add(GestureEffect.ClickAtCursor("left"))
                    }
                }
            }

            State.Multi -> {
                val duration = nowMs - multiStartTime
                if (gestureControl && !multiMoved && maxPointers == 3 && duration <= 650L) {
                    effects.add(GestureEffect.ClickAtCursor("middle"))
                }
            }

            else -> Unit
        }
    }

    private fun averageDistance(
        pointers: Collection<GesturePointer>,
        cx: Float,
        cy: Float
    ): Float {
        if (pointers.isEmpty()) return 0f
        var total = 0.0
        for (pointer in pointers) {
            total += hypot(pointer.x - cx, pointer.y - cy).toDouble()
        }
        return (total / pointers.size).toFloat()
    }

    private fun replaceActive(current: Map<Int, GesturePointer>) {
        active.clear()
        active.putAll(current)
    }
}
