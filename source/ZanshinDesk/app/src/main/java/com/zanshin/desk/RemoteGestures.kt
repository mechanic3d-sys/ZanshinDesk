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
    /** Relative cursor travel in view pixels (Cursor mode works like a touchpad). */
    data class PointerMoveBy(val dx: Float, val dy: Float) : GestureEffect

    /** Absolute click in view coordinates (touch/direct mode and cursor-mode taps). */
    data class Tap(val x: Float, val y: Float, val button: String = "left") : GestureEffect

    /** Begin holding a mouse button (Cursor mode long-press drag). */
    data class ButtonDown(val x: Float, val y: Float, val button: String = "left") : GestureEffect

    data class ButtonUp(val button: String = "left") : GestureEffect

    data class Wheel(val notches: Int) : GestureEffect

    data class Zoom(val factor: Float, val focusX: Float, val focusY: Float) : GestureEffect

    data class Pan(val dx: Float, val dy: Float) : GestureEffect
}

/**
 * Pure gesture state machine for the remote desktop overlay.
 *
 * Design rules:
 *  - coordinates are absolute view coordinates transformed by the UI through the
 *    current display mode (Fit/Fill/Stretch), viewport zoom and pan;
 *  - Cursor mode is a relative touchpad: swiping moves the real Windows cursor
 *    by the finger's travel without jumping to the touch point; a tap is a
 *    left click at the current cursor, holding still starts a held
 *    left-button drag (move, then release), two-finger tap is a right click,
 *    pinch zooms, free-axis two-finger drag pans the viewport, remaining
 *    vertical free-axis drag scrolls the wheel;
 *  - Touch (Direct) mode: a tap clicks at that point, long press is a right
 *    click, a drag pans only when the viewport can pan, otherwise it is ignored
 *    (no accidental clicks while scrolling/zooming);
 *  - two-finger tap is a right click, three-finger tap is a middle click;
 *  - oversize palm touches are ignored from down to up without blocking other
 *    fingers; lifting one finger from a multi-touch gesture never emits a click.
 */
class RemoteGestureEngine(private val config: GestureConfig) {
    private enum class State { Idle, Pending, PointerDrag, ViewportPan, Blocked, Multi }

    private val active = LinkedHashMap<Int, GesturePointer>()
    private val ignored = HashSet<Int>()
    private var state = State.Idle

    private var startX = 0f
    private var startY = 0f
    private var singleStartTime = 0L
    private var lastSingleX = 0f
    private var lastSingleY = 0f
    private var gestureControl = false
    private var gestureTouchMode = TouchMode.Cursor
    private var gesturePanX = false
    private var gesturePanY = false
    private var longPressFired = false
    private var heldButton: String? = null

    private var residual = false
    private var residualStartX = 0f
    private var residualStartY = 0f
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
     * Feeds the complete set of currently pressed pointers. `panX`/`panY`
     * describe which axes of the current viewport can actually move, so
     * two-finger drags pan only where content overflows and otherwise scroll.
     */
    fun update(
        samples: List<GesturePointer>,
        nowMs: Long,
        controlEnabled: Boolean,
        touchMode: TouchMode,
        panX: Boolean = false,
        panY: Boolean = false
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
                beginMulti(current.values, nowMs, controlEnabled, touchMode, panX, panY)
                replaceActive(current)
                return effects
            }
            // Exactly one accepted pointer.
            val pointer = current.values.first()
            if (prevCount == 0 || active.keys.first() != pointer.id) {
                beginSingle(pointer, nowMs, controlEnabled, touchMode, panX, panY)
                replaceActive(current)
                // Cursor mode: touching down only anchors a future relative
                // swipe; the Windows cursor must not jump under the finger.
                return effects
            }
            when (state) {
                State.Pending -> handlePendingMove(
                    pointer, controlEnabled, touchMode, effects
                )

                State.PointerDrag -> {
                    val dx = pointer.x - lastSingleX
                    val dy = pointer.y - lastSingleY
                    if (dx != 0f || dy != 0f) {
                        effects.add(
                            GestureEffect.PointerMoveBy(
                                dx * config.cursorGain,
                                dy * config.cursorGain
                            )
                        )
                    }
                }

                State.ViewportPan -> {
                    val dx = pointer.x - lastSingleX
                    val dy = pointer.y - lastSingleY
                    addPan(dx, dy, effects)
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
            residualStartX = pointer.x
            residualStartY = pointer.y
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
                resetMultiBaseline(current.values, resetGestureStart = false)
            } else {
                residual = true
                val pointer = current.values.first()
                lastSingleX = pointer.x
                lastSingleY = pointer.y
                residualStartX = pointer.x
                residualStartY = pointer.y
            }
            replaceActive(current)
            return effects
        }

        if (residual || newCount == 1) {
            val pointer = current.values.first()
            val dx = pointer.x - lastSingleX
            val dy = pointer.y - lastSingleY
            if (hypot(pointer.x - residualStartX, pointer.y - residualStartY) >
                config.tapSlopPx
            ) {
                multiMoved = true
            }
            if (gesturePanX || gesturePanY) {
                addPan(dx, dy, effects)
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
     * still down. In Cursor mode this starts a held left-button drag; in Touch
     * mode it emits a right click once.
     */
    fun onLongPress(nowMs: Long): List<GestureEffect> {
        if (state != State.Pending || longPressFired || !gestureControl) return emptyList()
        if (nowMs - singleStartTime < config.longPressMs) return emptyList()
        val moved = hypot(lastSingleX - startX, lastSingleY - startY)
        if (moved > config.tapSlopPx) return emptyList()
        longPressFired = true
        return if (gestureTouchMode == TouchMode.Cursor) {
            state = State.PointerDrag
            heldButton = "left"
            listOf(GestureEffect.ButtonDown(startX, startY, "left"))
        } else {
            listOf(GestureEffect.Tap(startX, startY, "right"))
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
        heldButton = null
    }

    private fun beginSingle(
        pointer: GesturePointer,
        nowMs: Long,
        controlEnabled: Boolean,
        touchMode: TouchMode,
        panX: Boolean,
        panY: Boolean
    ) {
        state = State.Pending
        startX = pointer.x
        startY = pointer.y
        singleStartTime = nowMs
        lastSingleX = pointer.x
        lastSingleY = pointer.y
        gestureControl = controlEnabled
        gestureTouchMode = touchMode
        gesturePanX = panX
        gesturePanY = panY
        longPressFired = false
        heldButton = null
        residual = false
        residualStartX = pointer.x
        residualStartY = pointer.y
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
        effects: MutableList<GestureEffect>
    ) {
        val moved = hypot(pointer.x - startX, pointer.y - startY)
        if (moved <= config.tapSlopPx && !longPressFired) return
        if (longPressFired) {
            // The long-press timer already changed the state; this branch is
            // only a safety net when a move races the timer.
            state = State.Blocked
            return
        }
        if (gestureControl && gestureTouchMode == TouchMode.Cursor) {
            state = State.PointerDrag
            // Include the travel accumulated before crossing touch slop so
            // the cursor keeps up with the finger from the first move.
            effects.add(
                GestureEffect.PointerMoveBy(
                    (pointer.x - startX) * config.cursorGain,
                    (pointer.y - startY) * config.cursorGain
                )
            )
        } else if (gesturePanX || gesturePanY) {
            state = State.ViewportPan
            addPan(pointer.x - lastSingleX, pointer.y - lastSingleY, effects)
        } else {
            state = State.Blocked
        }
    }

    private fun beginMulti(
        pointers: Collection<GesturePointer>,
        nowMs: Long,
        controlEnabled: Boolean,
        touchMode: TouchMode,
        panX: Boolean,
        panY: Boolean
    ) {
        state = State.Multi
        residual = false
        multiMoved = false
        pinching = false
        wheelAccum = 0f
        longPressFired = false
        heldButton = null
        maxPointers = pointers.size
        multiStartTime = nowMs
        gestureControl = controlEnabled
        gestureTouchMode = touchMode
        gesturePanX = panX
        gesturePanY = panY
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
            if (dx != 0f || dy != 0f) addPan(dx, dy, effects, allowWheel = false)
            multiMoved = true
        } else {
            if (dx != 0f || dy != 0f) addPan(dx, dy, effects)
            if (hypot(cx - multiStartCx, cy - multiStartCy) > config.tapSlopPx) {
                multiMoved = true
            }
        }

        lastCx = cx
        lastCy = cy
        lastDistance = distance
    }

    /**
     * Two-finger drag: pan on axes where the viewport overflows; on a free
     * vertical axis scroll the Windows wheel. This keeps vertical scrolling
     * available in Fill mode on portrait screens (where only X overflows).
     */
    private fun addPan(
        dx: Float,
        dy: Float,
        effects: MutableList<GestureEffect>,
        allowWheel: Boolean = true
    ) {
        val panDx = if (gesturePanX) dx else 0f
        val panDy = if (gesturePanY) dy else 0f
        if (panDx != 0f || panDy != 0f) {
            effects.add(GestureEffect.Pan(panDx, panDy))
        }
        if (allowWheel && !gesturePanY && gestureControl && dy != 0f && config.wheelStepPx > 0f) {
            wheelAccum += dy
            val notches = (wheelAccum / config.wheelStepPx).toInt()
            if (notches != 0) {
                wheelAccum -= notches * config.wheelStepPx
                effects.add(GestureEffect.Wheel(notches))
            }
        }
    }

    private fun finishGesture(nowMs: Long, effects: MutableList<GestureEffect>) {
        when (state) {
            State.Pending -> {
                if (gestureControl && !longPressFired) {
                    effects.add(GestureEffect.Tap(startX, startY, "left"))
                }
            }

            State.PointerDrag -> {
                val button = heldButton
                if (button != null) {
                    heldButton = null
                    effects.add(GestureEffect.ButtonUp(button))
                }
            }

            State.Multi -> {
                val duration = nowMs - multiStartTime
                if (gestureControl && !multiMoved && duration <= 650L) {
                    when (maxPointers) {
                        2 -> effects.add(GestureEffect.Tap(multiStartCx, multiStartCy, "right"))
                        3 -> effects.add(GestureEffect.Tap(multiStartCx, multiStartCy, "middle"))
                    }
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
