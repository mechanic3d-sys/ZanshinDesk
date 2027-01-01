package com.zanshin.desk

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.view.MotionEvent
import androidx.activity.compose.BackHandler
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.LinearEasing
import androidx.compose.animation.core.animateFloat
import androidx.compose.animation.core.infiniteRepeatable
import androidx.compose.animation.core.rememberInfiniteTransition
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.imePadding
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.statusBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material3.ExperimentalMaterial3Api
import androidx.compose.material3.Icon
import androidx.compose.material3.ModalBottomSheet
import androidx.compose.material3.Slider
import androidx.compose.material3.Text
import androidx.compose.material3.rememberModalBottomSheetState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.pointerInteropFilter
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.platform.LocalSoftwareKeyboardController
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import kotlin.math.roundToInt
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import org.webrtc.RendererCommon
import org.webrtc.VideoFrame
import org.webrtc.VideoSink

private val ScreenBackground = Color(0xFF050818)
private val ControlBarGlass = Color(0xCC0C1233)
private const val HUD_AUTO_HIDE_MS = 3_000L
private const val HUD_ACTIVITY_THROTTLE_MS = 200L

private class TimerHolder {
    var job: Job? = null
    var lastActivityMs: Long = 0L
}

private class RemoteRendererHolder {
    var renderer: ZanshinSurfaceViewRenderer? = null
    var sink: VideoSink? = null
}

/** Counts frames presented by the renderer without touching the frame itself. */
private class CountingVideoSink(
    private val target: VideoSink,
    private val tracker: RenderFpsTracker
) : VideoSink {
    override fun onFrame(frame: VideoFrame) {
        tracker.onFrame(SystemClock.elapsedRealtime())
        target.onFrame(frame)
    }
}

private fun Context.findActivity(): Activity? {
    var context: Context = this
    while (context is ContextWrapper) {
        if (context is Activity) return context
        context = context.baseContext
    }
    return null
}

/**
 * Полноэкранный удалённый рабочий стол: WebRTC-видео (аппаратное
 * декодирование MediaCodec, масштабирование с сохранением пропорций),
 * zoom/pan вьюпорта, настройки потока (FPS/качество/разрешение/битрейт),
 * оверлей статистики и управление мышью/клавиатурой через DataChannel
 * `control`.
 *
 * Жесты (чистая логика — в [RemoteGestureEngine]):
 *  - один палец: в режиме «Касание» тап — клик в точке, удержание — ПКМ;
 *    в режиме «Курсор» свайп двигает курсор относительно (как тачпад),
 *    тап — ЛКМ в текущей позиции, удержание + свайп — перетаскивание;
 *  - два пальца: щипок — масштаб 1×..3×, перетаскивание — панорама
 *    увеличенного изображения, а при 1× — прокрутка колесом;
 *  - три пальца (короткий тап) — средняя кнопка;
 *  - ладонные касания (крупный touchMajor) игнорируются.
 */
@OptIn(ExperimentalComposeUiApi::class, ExperimentalMaterial3Api::class)
@Composable
fun ConnectionScreen(
    session: Session,
    controlReady: Boolean,
    viewerSettings: ViewerSettings,
    onViewerSettingsChange: (ViewerSettings) -> Unit,
    onClose: () -> Unit,
    onAttachRenderer: (VideoSink) -> Unit,
    onDetachRenderer: (VideoSink) -> Unit,
    onSendControl: (String) -> Boolean
) {
    val state = session.state
    val connectedState = state as? ConnectionState.Connected
    val connected = connectedState != null
    var frameWidth by remember { mutableStateOf<Int?>(null) }
    var frameHeight by remember { mutableStateOf<Int?>(null) }
    val mainHandler = remember { Handler(Looper.getMainLooper()) }
    val rendererEvents = remember(mainHandler) {
        object : RendererCommon.RendererEvents {
            override fun onFirstFrameRendered() = Unit

            override fun onFrameResolutionChanged(
                videoWidth: Int,
                videoHeight: Int,
                rotation: Int
            ) {
                val rotated = rotation == 90 || rotation == 270
                val width = if (rotated) videoHeight else videoWidth
                val height = if (rotated) videoWidth else videoHeight
                mainHandler.post {
                    frameWidth = width.takeIf { it > 0 }
                    frameHeight = height.takeIf { it > 0 }
                }
            }
        }
    }
    val videoWidth = frameWidth ?: connectedState?.videoWidth
    val videoHeight = frameHeight ?: connectedState?.videoHeight
    val settings = viewerSettings

    var showSettings by remember { mutableStateOf(false) }
    var hudVisible by remember { mutableStateOf(true) }
    // После подключения управление включено по умолчанию; канал ещё может
    // доготавливаться (controlReady), а Cursor mode — режим по умолчанию.
    var controlEnabled by remember { mutableStateOf(true) }
    var leftButtonDown by remember { mutableStateOf(false) }
    var gestureButtonDown by remember { mutableStateOf(false) }
    var keyboardOpen by remember { mutableStateOf(false) }
    var typedText by remember { mutableStateOf("") }
    var viewSize by remember { mutableStateOf(IntSize.Zero) }
    var viewport by remember { mutableStateOf(ViewportTransform()) }
    var renderFps by remember { mutableStateOf<Int?>(null) }

    val sendControl by rememberUpdatedState(onSendControl)
    val attachRenderer by rememberUpdatedState(onAttachRenderer)
    val detachRenderer by rememberUpdatedState(onDetachRenderer)
    val density = LocalDensity.current
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val activity = remember(context) { context.findActivity() }
    val display = activity?.windowManager?.defaultDisplay
    val displayRefreshRate = display?.refreshRate ?: 0f
    DisposableEffect(activity, settings.stream.fps) {
        val window = activity?.window
        val previous = window?.attributes?.preferredRefreshRate ?: 0f
        val requested = settings.stream.fps
        val rate = display?.let { screen -> screen.supportedModes.filter {
            it.physicalWidth == screen.mode.physicalWidth &&
                it.physicalHeight == screen.mode.physicalHeight
        }.map { it.refreshRate }.filter { it >= requested - 1f }.minOrNull() }
        if (window != null && requested > 60 && rate != null) {
            window.attributes = window.attributes.apply { preferredRefreshRate = rate }
        }
        onDispose {
            if (window != null && requested > 60 && rate != null) {
                window.attributes = window.attributes.apply { preferredRefreshRate = previous }
            }
        }
    }

    val gestureConfig = remember(density) {
        with(density) {
            GestureConfig(
                tapSlopPx = 10.dp.toPx(),
                longPressMs = 450L,
                // Крупное пятно контакта (ладонь/запястье) игнорируется; обычный
                // палец даёт существенно меньший touchMajor.
                palmSizePx = 100.dp.toPx(),
                pinchSlopPx = 12.dp.toPx(),
                wheelStepPx = 48.dp.toPx(),
                cursorGain = 1f
            )
        }
    }
    val gestureEngine = remember(gestureConfig) { RemoteGestureEngine(gestureConfig) }
    val longPressTimer = remember { TimerHolder() }
    val hudTimer = remember { TimerHolder() }
    val renderTracker = remember { RenderFpsTracker() }
    val renderHolder = remember { RemoteRendererHolder() }

    fun cancelHudTimer() {
        hudTimer.job?.cancel()
        hudTimer.job = null
    }

    fun scheduleHudHide() {
        cancelHudTimer()
        if (!connected || !hudVisible || showSettings || keyboardOpen) return
        hudTimer.job = scope.launch {
            delay(HUD_AUTO_HIDE_MS)
            if (!showSettings && !keyboardOpen) hudVisible = false
        }
    }

    /** Любое касание/движение/открытие меню показывает HUD и перезапускает таймер. */
    fun markUserActivity() {
        if (!connected) return
        if (!hudVisible) hudVisible = true
        if (showSettings) {
            cancelHudTimer()
            return
        }
        val now = SystemClock.uptimeMillis()
        if (hudTimer.job?.isActive == true && now - hudTimer.lastActivityMs in 0..HUD_ACTIVITY_THROTTLE_MS) {
            return
        }
        hudTimer.lastActivityMs = now
        scheduleHudHide()
    }

    fun toggleHud() {
        if (hudVisible) {
            hudVisible = false
            cancelHudTimer()
        } else {
            hudVisible = true
            scheduleHudHide()
        }
    }

    fun releaseHeldButtons(allowSend: Boolean) {
        if (leftButtonDown) {
            leftButtonDown = false
            if (allowSend) sendControl(controlMouseButton("left", "up"))
        }
        if (gestureButtonDown) {
            gestureButtonDown = false
            if (allowSend) sendControl(controlMouseButton("left", "up"))
        }
    }

    // Явное закрытие: сначала отпускаем зажатые кнопки (пока DataChannel ещё
    // открыт), затем отключаемся. Это предотвращает «залипшую» кнопку мыши.
    fun closeConnection() {
        longPressTimer.job?.cancel()
        longPressTimer.job = null
        cancelHudTimer()
        gestureEngine.cancel()
        releaseHeldButtons(controlReady)
        onClose()
    }

    BackHandler(onBack = { if (showSettings) showSettings = false else closeConnection() })

    // --- Ориентация: горизонтально при подключении, обычная после выхода ---
    LaunchedEffect(settings.orientation, activity) {
        if (activity != null) {
            activity.requestedOrientation = when (settings.orientation) {
                // Auto означает «горизонтально при подключении», а после
                // закрытия экрана трансляции возвращается обычная ориентация.
                ScreenOrientation.Auto -> ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
                ScreenOrientation.Portrait -> ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                ScreenOrientation.Landscape -> ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
            }
        }
    }

    // --- Fullscreen: отдельный переключатель системных панелей ---
    LaunchedEffect(settings.fullscreen, activity) {
        val window = activity?.window ?: return@LaunchedEffect
        val controller = WindowCompat.getInsetsController(window, window.decorView)
        controller.systemBarsBehavior =
            WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
        if (settings.fullscreen) {
            controller.hide(WindowInsetsCompat.Type.systemBars())
        } else {
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
    }

    DisposableEffect(activity) {
        onDispose {
            if (activity != null) {
                val window = activity.window
                WindowCompat.getInsetsController(window, window.decorView)
                    .show(WindowInsetsCompat.Type.systemBars())
                activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
            longPressTimer.job?.cancel()
            cancelHudTimer()
            gestureEngine.cancel()
            if (renderHolder.sink != null) {
                detachRenderer(renderHolder.sink!!)
                renderHolder.sink = null
            }
            releaseHeldButtons(controlReady)
        }
    }

    // Новое подключение: управление и HUD включены по умолчанию.
    LaunchedEffect(controlReady) {
        if (controlReady) controlEnabled = true
    }
    LaunchedEffect(connected) {
        if (connected) {
            hudVisible = true
            renderTracker.reset()
            scheduleHudHide()
        } else {
            cancelHudTimer()
            hudVisible = true
            renderFps = null
            renderTracker.reset()
            frameWidth = null
            frameHeight = null
            viewport = ViewportTransform()
        }
    }
    LaunchedEffect(showSettings) {
        if (showSettings) {
            cancelHudTimer()
        } else {
            if (connected) markUserActivity()
        }
    }
    LaunchedEffect(connected, renderTracker) {
        while (connected) {
            delay(500L)
            renderFps = renderTracker.fps(SystemClock.elapsedRealtime())
        }
    }

    // Сброс временных состояний при обрыве связи или закрытии канала управления.
    LaunchedEffect(connected, controlReady, controlEnabled) {
        if (!connected || !controlReady || !controlEnabled) {
            releaseHeldButtons(connected && controlReady)
            keyboardOpen = false
            longPressTimer.job?.cancel()
            longPressTimer.job = null
            gestureEngine.cancel()
        }
        if (!connected) {
            viewport = ViewportTransform()
        }
    }
    LaunchedEffect(keyboardOpen) {
        if (!keyboardOpen) {
            focusManager.clearFocus()
            keyboard?.hide()
            if (connected && !showSettings) markUserActivity()
        }
    }
    LaunchedEffect(videoWidth, videoHeight, viewSize, settings.displayMode) {
        if (viewSize.width > 0 && viewSize.height > 0) {
            viewport = clampViewport(
                viewport,
                viewSize.width.toFloat(),
                viewSize.height.toFloat(),
                videoWidth,
                videoHeight,
                settings.displayMode
            )
        }
    }

    fun currentNormalized(x: Float, y: Float): NormalizedPoint? {
        if (viewSize.width <= 0 || viewSize.height <= 0) return null
        return mapTouchToNormalizedWithViewport(
            x, y,
            viewSize.width.toFloat(), viewSize.height.toFloat(),
            videoWidth, videoHeight, viewport, settings.displayMode
        )
    }

    fun handleEffects(effects: List<GestureEffect>) {
        if (effects.isEmpty()) return
        val vw = viewSize.width.toFloat()
        val vh = viewSize.height.toFloat()
        for (effect in effects) {
            when (effect) {
                is GestureEffect.PointerMoveBy -> {
                    if (!controlReady || !controlEnabled) continue
                    val delta = cursorDeltaToNormalized(
                        effect.dx, effect.dy, vw, vh,
                        videoWidth, videoHeight, viewport, settings.displayMode
                    ) ?: continue
                    if (delta.x != 0f || delta.y != 0f) {
                        sendControl(controlMouseMoveBy(delta.x, delta.y))
                    }
                }

                is GestureEffect.Tap -> {
                    if (!controlReady || !controlEnabled) continue
                    val cursorMode = settings.touchMode == TouchMode.Cursor
                    val point = if (cursorMode) null else currentNormalized(effect.x, effect.y) ?: continue
                    if (leftButtonDown && effect.button == "left") {
                        // Тап при зажатой ЛКМ отпускает кнопку: в режиме курсора
                        // в его текущей позиции, в режиме касания — в точке тапа.
                        leftButtonDown = false
                        gestureButtonDown = false
                        sendControl(
                            if (point != null) {
                                controlMouseButton("left", "up", point.x, point.y)
                            } else {
                                controlMouseButton("left", "up")
                            }
                        )
                    } else if (!leftButtonDown) {
                        sendControl(
                            if (point != null) {
                                controlMouseButton(effect.button, "tap", point.x, point.y)
                            } else {
                                controlMouseButton(effect.button, "tap")
                            }
                        )
                    }
                }

                is GestureEffect.ButtonDown -> {
                    if (!controlReady || !controlEnabled) continue
                    val cursorMode = settings.touchMode == TouchMode.Cursor
                    val point = if (cursorMode) null else currentNormalized(effect.x, effect.y) ?: continue
                    gestureButtonDown = true
                    if (!leftButtonDown) {
                        sendControl(
                            if (point != null) {
                                controlMouseButton("left", "down", point.x, point.y)
                            } else {
                                controlMouseButton("left", "down")
                            }
                        )
                    }
                }

                is GestureEffect.ButtonUp -> {
                    if (gestureButtonDown) {
                        gestureButtonDown = false
                        leftButtonDown = false
                        if (controlReady) sendControl(controlMouseButton("left", "up"))
                    }
                }

                is GestureEffect.Wheel -> {
                    if (controlReady && controlEnabled) {
                        sendControl(controlMouseWheel(effect.notches.toFloat()))
                    }
                }

                is GestureEffect.Zoom -> {
                    if (vw <= 0f || vh <= 0f) continue
                    viewport = zoomViewport(
                        viewport, effect.factor, effect.focusX, effect.focusY,
                        vw, vh, videoWidth, videoHeight, settings.displayMode
                    )
                }

                is GestureEffect.Pan -> {
                    if (vw <= 0f || vh <= 0f) continue
                    viewport = panViewport(
                        viewport, effect.dx, effect.dy, vw, vh, videoWidth, videoHeight,
                        settings.displayMode
                    )
                }
            }
        }
    }

    // --- Слой касаний: один pointerInteropFilter + чистая машина жестов ---
    val touchModifier = Modifier
        .fillMaxSize()
        .onSizeChanged { viewSize = it }
        .pointerInteropFilter { event ->
            if (!connected) return@pointerInteropFilter false
            markUserActivity()
            val action = event.actionMasked
            if (action == MotionEvent.ACTION_SCROLL) {
                if (controlEnabled && controlReady) {
                    val scroll = event.getAxisValue(MotionEvent.AXIS_VSCROLL)
                    if (scroll.isFinite() && scroll != 0f) {
                        sendControl(controlMouseWheel(scroll))
                    }
                }
                return@pointerInteropFilter true
            }

            // Ладонь, коснувшаяся экрана во время удержания пальца, не должна
            // сбрасывать таймер долгого нажатия: движок её игнорирует.
            val pointerIsPalm = (action == MotionEvent.ACTION_DOWN ||
                action == MotionEvent.ACTION_POINTER_DOWN ||
                action == MotionEvent.ACTION_POINTER_UP) &&
                event.getTouchMajor(event.actionIndex) >= gestureConfig.palmSizePx
            val startsLongPress = (action == MotionEvent.ACTION_DOWN ||
                action == MotionEvent.ACTION_POINTER_DOWN) && !pointerIsPalm
            when {
                startsLongPress -> {
                    longPressTimer.job?.cancel()
                    longPressTimer.job = scope.launch {
                        // Небольшой запас, чтобы eventTime(Action.Down) гарантированно
                        // отстоял от вызова onLongPress минимум на longPressMs.
                        delay(gestureConfig.longPressMs + 24L)
                        handleEffects(gestureEngine.onLongPress(SystemClock.uptimeMillis()))
                    }
                }

                action == MotionEvent.ACTION_POINTER_DOWN ||
                    action == MotionEvent.ACTION_UP ||
                    action == MotionEvent.ACTION_CANCEL ||
                    (action == MotionEvent.ACTION_POINTER_UP && !pointerIsPalm) -> {
                    longPressTimer.job?.cancel()
                    longPressTimer.job = null
                }
            }

            if (action == MotionEvent.ACTION_CANCEL) {
                gestureEngine.cancel()
                if (gestureButtonDown) {
                    gestureButtonDown = false
                    if (controlReady) sendControl(controlMouseButton("left", "up"))
                }
                return@pointerInteropFilter true
            }

            val upIndex = if (action == MotionEvent.ACTION_POINTER_UP) event.actionIndex else -1
            val samples = ArrayList<GesturePointer>(event.pointerCount)
            if (action != MotionEvent.ACTION_UP) {
                for (index in 0 until event.pointerCount) {
                    if (index == upIndex) continue
                    samples.add(
                        GesturePointer(
                            id = event.getPointerId(index),
                            x = event.getX(index),
                            y = event.getY(index),
                            size = event.getTouchMajor(index)
                        )
                    )
                }
            }
            val axes = viewportPanAxes(
                viewport,
                viewSize.width.toFloat(),
                viewSize.height.toFloat(),
                videoWidth,
                videoHeight,
                settings.displayMode
            )
            val effects = gestureEngine.update(
                samples = samples,
                nowMs = event.eventTime,
                controlEnabled = controlEnabled,
                touchMode = settings.touchMode,
                panX = axes.x,
                panY = axes.y
            )
            handleEffects(effects)
            true
        }

    Box(Modifier.fillMaxSize().background(ScreenBackground).clipToBounds()) {
        // --- Видео: SurfaceViewRenderer + аппаратный декодер WebRTC ---
        AndroidView(
            factory = { ctx ->
                val renderer = ZanshinSurfaceViewRenderer(ctx).apply {
                    init(WebRtcEngine.eglContext(ctx), rendererEvents)
                    setScalingType(RendererCommon.ScalingType.SCALE_ASPECT_FIT)
                    setEnableHardwareScaler(true)
                    setMirror(false)
                    setKeepScreenOn(true)
                }
                val sink = CountingVideoSink(renderer, renderTracker)
                renderHolder.renderer = renderer
                renderHolder.sink = sink
                attachRenderer(sink)
                renderer
            },
            update = { renderer ->
                renderer.setKeepScreenOn(true)
                val aspect = if (videoWidth != null && videoHeight != null &&
                    videoWidth > 0 && videoHeight > 0
                ) {
                    videoWidth.toFloat() / videoHeight.toFloat()
                } else {
                    0f
                }
                renderer.setFrameAspect(aspect)
            },
            onRelease = { renderer ->
                val sink = renderHolder.sink
                if (sink != null) detachRenderer(sink) else detachRenderer(renderer)
                renderHolder.sink = null
                renderHolder.renderer = null
                runCatching { renderer.release() }
            },
            // SurfaceView — отдельный слой, который не следует надёжно за
            // View-масштабом/сдвигом. Поэтому выставляем ему реальные границы
            // контента: в Fit это прямоугольник с чёрными полями, в Fill/зуме
            // он больше экрана и обрезается экраном, в Stretch — во весь экран.
            modifier = Modifier.layout { measurable, constraints ->
                val maxWidth = constraints.maxWidth
                val maxHeight = constraints.maxHeight
                if (maxWidth <= 0 || maxHeight <= 0) {
                    val placeable = measurable.measure(constraints)
                    return@layout layout(placeable.width, placeable.height) {
                        placeable.place(0, 0)
                    }
                }
                val viewportRect = displayViewportRect(
                    maxWidth.toFloat(),
                    maxHeight.toFloat(),
                    videoWidth,
                    videoHeight,
                    viewport,
                    settings.displayMode
                )
                val width = viewportRect.width.roundToInt().coerceAtLeast(1)
                val height = viewportRect.height.roundToInt().coerceAtLeast(1)
                val left = viewportRect.left.roundToInt()
                val top = viewportRect.top.roundToInt()
                val placeable = measurable.measure(Constraints.fixed(width, height))
                layout(maxWidth, maxHeight) {
                    placeable.place(left, top)
                }
            }
        )

        // --- Сенсорный слой: жесты управления поверх видео ---
        Box(touchModifier)

        // --- Экран ожидания/переподключения/ошибки ---
        if (!connected) {
            ConnectionOverlay(session = session, onClose = ::closeConnection)
        }

        // --- Плашка «трансляция приостановлена на компьютере» ---
        val pausedByHost = connectedState?.paused == true
        AnimatedVisibility(
            visible = pausedByHost && !showSettings && (!connected || hudVisible),
            enter = fadeIn(tween(220)),
            exit = fadeOut(tween(180)),
            modifier = Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(top = 78.dp)
        ) {
            GlassCard(Modifier.pointerInteropFilter { true }, 50.dp) {
                Text(
                    "Трансляция приостановлена на компьютере",
                    Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                    color = Color(0xFFDCE6FF),
                    fontSize = 12.5.sp,
                    fontWeight = FontWeight.SemiBold
                )
            }
        }

        // --- Верхняя панель HUD (скрывается по бездействию и кнопкой) ---
        val showTopBar = !connected || hudVisible
        if (showTopBar) {
            // Прозрачный блокиратор: тапы по имени компьютера/фону шапки не должны
            // проваливаться в удалённый рабочий стол.
            Box(
                Modifier
                    .align(Alignment.TopStart)
                    .fillMaxWidth()
                    .statusBarsPadding()
                    .height(76.dp)
                    .pointerInteropFilter {
                        markUserActivity()
                        true
                    }
            )
            Row(
                Modifier.align(Alignment.TopStart).fillMaxWidth().statusBarsPadding().padding(12.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                Box(
                    Modifier.size(42.dp)
                        .clip(CircleShape)
                        .background(ControlBarGlass)
                        .border(
                            1.dp,
                            Brush.linearGradient(listOf(Color(0x99C4D1FF), Color(0x66806BFF))),
                            CircleShape
                        )
                        .pressable(onClick = {
                            markUserActivity()
                            closeConnection()
                        }),
                    contentAlignment = Alignment.Center
                ) {
                    Icon(Icons.AutoMirrored.Rounded.ArrowBack, contentDescription = "Назад", tint = Color.White)
                }
                Spacer(Modifier.width(10.dp))
                GlassCard(Modifier.weight(1f, fill = false), 18.dp) {
                    Column(Modifier.padding(horizontal = 14.dp, vertical = 7.dp)) {
                        Text(
                            session.computer.name,
                            color = Color.White,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.SemiBold,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                        Text(
                            connectionHeadline(state),
                            color = connectionColor(state),
                            fontSize = 11.5.sp,
                            fontWeight = FontWeight.Medium,
                            maxLines = 1,
                            overflow = TextOverflow.Ellipsis
                        )
                    }
                }
                Spacer(Modifier.width(8.dp))
                TopRoundButton(
                    label = "i",
                    active = settings.statsVisible,
                    onClick = {
                        markUserActivity()
                        onViewerSettingsChange(settings.copy(statsVisible = !settings.statsVisible))
                    }
                )
                Spacer(Modifier.width(8.dp))
                TopRoundButton(
                    label = "⚙",
                    active = showSettings,
                    onClick = {
                        markUserActivity()
                        showSettings = true
                    }
                )
                if (connected) {
                    Spacer(Modifier.width(8.dp))
                    TopRoundButton(
                        label = "▾",
                        active = false,
                        onClick = {
                            toggleHud()
                        }
                    )
                }
            }
        } else if (connected) {
            // Та же кнопка в той же позиции (top-end), что и в верхней панели:
            // повторное нажатие возвращает HUD.
            TopRoundButton(
                label = "▸",
                active = true,
                onClick = { toggleHud() },
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .statusBarsPadding()
                    .padding(12.dp)
            )
        }

        if (settings.statsVisible && connectedState != null && !showSettings && (!connected || hudVisible)) {
            StreamStatsOverlay(
                state = connectedState,
                renderFps = renderFps,
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .statusBarsPadding()
                    .padding(top = 76.dp, end = 12.dp)
                    .pointerInteropFilter {
                        markUserActivity()
                        true
                    }
            )
        }

        // --- Нижняя панель управления (только при активном соединении и HUD) ---
        if (connected && hudVisible) {
            Box(
                Modifier.align(Alignment.BottomCenter).fillMaxWidth(),
                contentAlignment = Alignment.BottomCenter
            ) {
            // Блокиратор фона панели: клики между чипами и по подсказке не
            // должны нажимать на удалённый рабочий стол под панелью.
            Box(Modifier.matchParentSize().pointerInteropFilter {
                markUserActivity()
                true
            })
            Column(
                Modifier.fillMaxWidth().navigationBarsPadding().imePadding()
                    .padding(horizontal = 12.dp, vertical = 12.dp),
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(8.dp)
            ) {
                AnimatedVisibility(
                    visible = keyboardOpen && controlReady,
                    enter = fadeIn(tween(180)),
                    exit = fadeOut(tween(140))
                ) {
                    KeyboardPanel(
                        text = typedText,
                        onTextChange = { next ->
                            val commands = textInputCommands(typedText, next)
                            for (command in commands) sendControl(command)
                            // Локальный буфер ограничен, чтобы поле не росло бесконечно.
                            typedText = if (next.length > 2048) "" else next
                        },
                        onKey = { vk -> sendControl(controlKey(vk)) }
                    )
                }
                Box(Modifier.fillMaxWidth(), contentAlignment = Alignment.Center) {
                    Row(
                        Modifier.horizontalScroll(rememberScrollState()),
                        horizontalArrangement = Arrangement.spacedBy(8.dp),
                        verticalAlignment = Alignment.CenterVertically
                    ) {
                        ControlChip(
                            text = if (controlEnabled) "Управление вкл." else "Управление",
                            active = controlEnabled,
                            enabled = true,
                            onClick = {
                                markUserActivity()
                                val next = !controlEnabled
                                longPressTimer.job?.cancel()
                                gestureEngine.cancel()
                                if (!next) {
                                    releaseHeldButtons(controlReady)
                                    keyboardOpen = false
                                }
                                controlEnabled = next
                            }
                        )
                        AnimatedVisibility(
                            visible = controlEnabled,
                            enter = fadeIn(tween(160)),
                            exit = fadeOut(tween(120))
                        ) {
                            Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                                ControlChip(
                                    text = "Режим: ${settings.touchMode.title}",
                                    active = settings.touchMode == TouchMode.Cursor,
                                    enabled = controlReady,
                                    onClick = {
                                        markUserActivity()
                                        val nextMode = if (settings.touchMode == TouchMode.Direct) {
                                            TouchMode.Cursor
                                        } else {
                                            TouchMode.Direct
                                        }
                                        longPressTimer.job?.cancel()
                                        gestureEngine.cancel()
                                        releaseHeldButtons(controlReady)
                                        onViewerSettingsChange(
                                            settings.copy(touchMode = nextMode)
                                        )
                                    }
                                )
                                ControlChip(
                                    text = if (leftButtonDown) "ЛКМ зажата" else "Зажать ЛКМ",
                                    active = leftButtonDown,
                                    enabled = controlReady,
                                    onClick = {
                                        markUserActivity()
                                        if (leftButtonDown) {
                                            leftButtonDown = false
                                            gestureButtonDown = false
                                            sendControl(controlMouseButton("left", "up"))
                                        } else {
                                            // Без координат: кнопка зажимается в текущей
                                            // позиции настоящего курсора Windows.
                                            sendControl(controlMouseButton("left", "down"))
                                            leftButtonDown = true
                                        }
                                    }
                                )
                                ControlChip(
                                    text = "Клавиатура",
                                    active = keyboardOpen,
                                    enabled = controlReady,
                                    onClick = {
                                        markUserActivity()
                                        if (keyboardOpen) {
                                            keyboardOpen = false
                                        } else {
                                            typedText = ""
                                            keyboardOpen = true
                                        }
                                    }
                                )
                            }
                        }
                        if (viewport.isZoomed) {
                            ControlChip(
                                text = "${"%.1f".format(viewport.scale)}× · Сброс",
                                active = true,
                                enabled = true,
                                onClick = {
                                    markUserActivity()
                                    viewport = ViewportTransform()
                                }
                            )
                        }
                    }
                }
                if (controlEnabled && controlReady && !keyboardOpen) {
                    Text(
                        if (settings.touchMode == TouchMode.Cursor) {
                            "Свайп — курсор · тап — ЛКМ · 2 пальца тап — ПКМ · удержание + свайп — перетаскивание"
                        } else {
                            "Тап — ЛКМ · удержание — ПКМ · 2 пальца тап — ПКМ · 2 пальца — прокрутка/масштаб · 3 — средняя кнопка"
                        },
                        color = Muted.copy(alpha = 0.85f),
                        fontSize = 11.sp,
                        textAlign = TextAlign.Center,
                        modifier = Modifier.padding(horizontal = 8.dp)
                    )
                } else if (controlEnabled && !controlReady) {
                    Text(
                        "Канал управления ещё устанавливается…",
                        color = Muted.copy(alpha = 0.85f),
                        fontSize = 11.sp,
                        textAlign = TextAlign.Center
                    )
                } else if (!controlEnabled) {
                    Text(
                        "Двумя пальцами: масштаб и панорама. Включите управление для кликов и клавиатуры.",
                        color = Muted.copy(alpha = 0.75f),
                        fontSize = 11.sp,
                        textAlign = TextAlign.Center,
                        modifier = Modifier.padding(horizontal = 8.dp)
                    )
                }
            }
            }
        }

        if (showSettings) {
            val sheetState = rememberModalBottomSheetState(skipPartiallyExpanded = true)
            ModalBottomSheet(
                onDismissRequest = { showSettings = false },
                sheetState = sheetState,
                containerColor = Color(0xFF10163A),
                contentColor = Color.White
            ) {
                StreamSettingsSheet(
                    settings = settings,
                    actualFps = connectedState?.targetFps,
                    actualWidth = connectedState?.videoWidth,
                    actualHeight = connectedState?.videoHeight,
                    displayRefreshRate = displayRefreshRate,
                    onSettingsChange = onViewerSettingsChange,
                    onDismiss = { showSettings = false }
                )
            }
        }
    }
}

@Composable
private fun TopRoundButton(
    label: String,
    active: Boolean,
    onClick: () -> Unit,
    modifier: Modifier = Modifier
) {
    val shape = CircleShape
    Box(
        modifier
            .size(42.dp)
            .clip(shape)
            .background(if (active) Color(0xCC5B8CFF) else ControlBarGlass)
            .border(
                1.dp,
                Brush.linearGradient(
                    if (active) {
                        listOf(Color(0xFFBFD0FF), Color(0xFFB39BFF))
                    } else {
                        listOf(Color(0x99C4D1FF), Color(0x66806BFF))
                    }
                ),
                shape
            )
            .pressable(onClick = onClick),
        contentAlignment = Alignment.Center
    ) {
        Text(
            label,
            color = Color.White,
            fontSize = 17.sp,
            fontWeight = FontWeight.SemiBold
        )
    }
}

@Composable
private fun StreamStatsOverlay(
    state: ConnectionState.Connected,
    renderFps: Int?,
    modifier: Modifier = Modifier
) {
    val rows = buildList {
        add("Разрешение" to "${state.videoWidth ?: "—"}×${state.videoHeight ?: "—"}")
        add(
            "FPS Capture / Encode (ПК)" to
                "${state.captureFps?.toString() ?: "—"} / ${state.encodeFps?.toString() ?: "—"}"
        )
        add(
            "FPS Receive / Render / Цель" to
                "${state.fps?.toString() ?: "—"} / ${renderFps?.toString() ?: "—"} / " +
                (state.targetFps?.toString() ?: "—")
        )
        val bitrateText = buildString {
            append(state.bitrateKbps?.let { formatBitrate(it) } ?: "—")
            if (state.targetBitrateKbps != null) {
                append(" / ${formatBitrate(state.targetBitrateKbps)}")
            }
        }
        add("Битрейт (факт / цель)" to bitrateText)
        state.diagnostics.forEach { (key, value) -> add(key to value) }
        add("Сеть (RTT)" to (state.pingMs?.let { "$it мс" } ?: "—"))
        val lossText = buildString {
            append(state.packetsLost?.toString() ?: "—")
            state.packetLossPercent?.let { append(" ($it%)") }
        }
        add("Потеря пакетов" to lossText)
        add("Джиттер" to (state.jitterMs?.let { "$it мс" } ?: "—"))
        add("Декодировано кадров" to (state.framesDecoded?.toString() ?: "—"))
        add("Пропущено кадров" to (state.framesDropped?.toString() ?: "—"))
        add("Кодек" to (state.codec ?: "—"))
        val encoderText = when {
            state.encoder == null -> "—"
            state.hardware == true -> "${state.encoder} (аппаратный)"
            state.hardware == false -> "${state.encoder} (программный)"
            else -> state.encoder
        }
        add("Энкодер ПК" to encoderText)
    }
    GlassCard(modifier.widthIn(min = 240.dp, max = 320.dp), 18.dp) {
        Column(
            Modifier.verticalScroll(rememberScrollState()).padding(horizontal = 14.dp, vertical = 12.dp),
            verticalArrangement = Arrangement.spacedBy(4.dp)
        ) {
            Text(
                "Статистика",
                color = Color.White,
                fontSize = 13.sp,
                fontWeight = FontWeight.Bold
            )
            for ((label, value) in rows) {
                Row(Modifier.fillMaxWidth()) {
                    Text(
                        label,
                        color = Muted,
                        fontSize = 10.5.sp,
                        modifier = Modifier.weight(1f)
                    )
                    Text(
                        value,
                        color = Color(0xFFE6ECFF),
                        fontSize = 10.5.sp,
                        fontWeight = FontWeight.Medium,
                        textAlign = TextAlign.End,
                        modifier = Modifier.weight(1.1f)
                    )
                }
            }
        }
    }
}

@Composable
private fun StreamSettingsSheet(
    settings: ViewerSettings,
    actualFps: Int?,
    actualWidth: Int?,
    actualHeight: Int?,
    displayRefreshRate: Float,
    onSettingsChange: (ViewerSettings) -> Unit,
    onDismiss: () -> Unit
) {
    val stream = settings.stream
    var draftBitrate by remember(stream.manualBitrateMbps, stream.autoBitrate) {
        mutableStateOf(stream.manualBitrateMbps)
    }
    var draftCustomWidth by remember { mutableStateOf(stream.customWidth.toString()) }
    var draftCustomHeight by remember { mutableStateOf(stream.customHeight.toString()) }
    Column(
        Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .navigationBarsPadding()
            .padding(horizontal = 20.dp)
            .padding(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Text("Настройки трансляции", color = Color.White, fontSize = 20.sp, fontWeight = FontWeight.Bold)
        Text(
            "Изменения применяются на лету и сохраняются на устройстве.",
            color = Muted,
            fontSize = 12.sp
        )

        SettingsLabel("Частота кадров")
        SegmentedOptions(
            options = listOf(
                0 to "Авто",
                30 to "30 FPS",
                60 to "60 FPS",
                90 to "90 FPS",
                120 to "120 FPS"
            ),
            selected = when (stream.fps) {
                0 -> 0
                in 1..44 -> 30
                in 45..74 -> 60
                in 75..104 -> 90
                else -> 120
            },
            onSelect = { fps ->
                onSettingsChange(settings.copy(stream = stream.copy(fps = fps)))
            }
        )
        val requestedFps = if (stream.fps == 0) null else stream.fps
        when {
            stream.fps == 0 ->
                Text(
                    "Авто: Host выбирает безопасный целевой FPS (60); фактическая частота зависит от дисплея, захвата и сети.",
                    color = Muted,
                    fontSize = 11.5.sp
                )
            actualFps != null && requestedFps != null && actualFps != requestedFps ->
                Text(
                    "Запрошено $requestedFps FPS, Host использует ближайшее поддерживаемое: $actualFps FPS.",
                    color = Color(0xFFFFD9A0),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium
                )
            requestedFps != null && displayRefreshRate > 0f &&
                requestedFps > displayRefreshRate + 2f ->
                Text(
                    "Экран устройства: ${displayRefreshRate.roundToInt()} Гц — $requestedFps FPS могут быть недоступны; фактический FPS ограничен дисплеем/декодером и сетью (смотрите статистику).",
                    color = Color(0xFFFFD9A0),
                    fontSize = 12.sp,
                    fontWeight = FontWeight.Medium
                )
            else ->
                Text(
                    "Целевой FPS. Если 90/120 FPS не поддерживаются дисплеем, кодировщиком или декодером Android, фактические значения будут ниже — смотрите статистику.",
                    color = Muted,
                    fontSize = 11.5.sp
                )
        }

        SettingsLabel("Приоритет")
        SegmentedOptions(
            options = StreamQuality.values().map { it to it.title },
            selected = stream.quality,
            onSelect = { quality ->
                onSettingsChange(settings.copy(stream = stream.copy(quality = quality)))
            }
        )
        Text(
            if (stream.quality == StreamQuality.Quality) {
                "Качество: выше битрейт и мягче компрессия; чуть больше задержка."
            } else {
                "Скорость: ниже задержка и меньше трафика, картинка резче на движениях."
            },
            color = Muted,
            fontSize = 11.5.sp
        )

        SettingsLabel("Разрешение")
        SegmentedOptions(
            options = StreamResolution.values().map { it to it.title },
            selected = stream.resolution,
            onSelect = { resolution ->
                onSettingsChange(settings.copy(stream = stream.copy(resolution = resolution)))
            }
        )
        if (actualWidth != null && actualHeight != null && actualWidth > 0 && actualHeight > 0) {
            Text(
                "Фактическое разрешение потока: $actualWidth×$actualHeight",
                color = Color(0xFFB8C7FF),
                fontSize = 12.sp,
                fontWeight = FontWeight.Medium
            )
        }
        if (stream.resolution == StreamResolution.Custom) {
            Row(
                Modifier.fillMaxWidth(),
                horizontalArrangement = Arrangement.spacedBy(10.dp),
                verticalAlignment = Alignment.CenterVertically
            ) {
                NumberField(
                    label = "Ширина",
                    value = draftCustomWidth,
                    modifier = Modifier.weight(1f),
                    onValueChange = { raw ->
                        draftCustomWidth = raw.filter { it.isDigit() }.take(4)
                        draftCustomWidth.toIntOrNull()?.let { parsed ->
                            if (parsed in 160..7680) {
                                onSettingsChange(
                                    settings.copy(
                                        stream = stream.copy(
                                            resolution = StreamResolution.Custom,
                                            customWidth = parsed and 1.inv()
                                        )
                                    )
                                )
                            }
                        }
                    }
                )
                Text("×", color = Muted, fontSize = 16.sp)
                NumberField(
                    label = "Высота",
                    value = draftCustomHeight,
                    modifier = Modifier.weight(1f),
                    onValueChange = { raw ->
                        draftCustomHeight = raw.filter { it.isDigit() }.take(4)
                        draftCustomHeight.toIntOrNull()?.let { parsed ->
                            if (parsed in 160..4320) {
                                onSettingsChange(
                                    settings.copy(
                                        stream = stream.copy(
                                            resolution = StreamResolution.Custom,
                                            customHeight = parsed and 1.inv()
                                        )
                                    )
                                )
                            }
                        }
                    }
                )
            }
            Text(
                "Пользовательское разрешение: чётные значения, 160–7680 × 160–4320. Host не увеличивает изображение выше разрешения рабочего стола; фактическое значение — в статистике.",
                color = Muted,
                fontSize = 11.5.sp
            )
        } else {
            Text(
                "Host масштабирует захват с сохранением пропорций и никогда не апскейлит выше рабочего стола; фактическое разрешение — в статистике.",
                color = Muted,
                fontSize = 11.5.sp
            )
        }

        SettingsLabel("Битрейт")
        SegmentedOptions(
            options = listOf(true to "Авто", false to "Вручную"),
            selected = stream.autoBitrate,
            onSelect = { auto ->
                onSettingsChange(
                    settings.copy(
                        stream = stream.copy(
                            autoBitrate = auto,
                            manualBitrateMbps = if (auto) stream.manualBitrateMbps else draftBitrate
                        )
                    )
                )
            }
        )
        if (stream.autoBitrate) {
            Text(
                "Авто: Host подбирает битрейт по разрешению, FPS и приоритету, снижает его при потерях.",
                color = Muted,
                fontSize = 11.5.sp
            )
        } else {
            Text(
                "${draftBitrate} Мбит/с — фиксированный потолок (Host может снизить при перегрузке сети).",
                color = Color(0xFFBFD0FF),
                fontSize = 12.5.sp,
                fontWeight = FontWeight.Medium
            )
            Slider(
                value = draftBitrate.toFloat(),
                onValueChange = { draftBitrate = it.roundToInt().coerceIn(1, 50) },
                onValueChangeFinished = {
                    onSettingsChange(
                        settings.copy(
                            stream = stream.copy(
                                autoBitrate = false,
                                manualBitrateMbps = draftBitrate
                            )
                        )
                    )
                },
                valueRange = 1f..50f,
                steps = 48
            )
        }

        SettingsLabel("Ориентация экрана")
        SegmentedOptions(
            options = ScreenOrientation.values().map { it to it.title },
            selected = settings.orientation,
            onSelect = { orientation ->
                onSettingsChange(settings.copy(orientation = orientation))
            }
        )
        Text(
            "Авто: при подключении экран переводится в горизонтальную ориентацию, после закрытия возвращается обычная ориентация приложения.",
            color = Muted,
            fontSize = 11.5.sp
        )

        SettingsLabel("Режим отображения")
        SegmentedOptions(
            options = DisplayMode.values().map { it to it.title },
            selected = settings.displayMode,
            onSelect = { mode ->
                onSettingsChange(settings.copy(displayMode = mode))
            }
        )
        Text(
            when (settings.displayMode) {
                DisplayMode.Fit -> "Fit: весь рабочий стол целиком, с чёрными полями при несовпадении пропорций."
                DisplayMode.Fill -> "Fill: заполняет экран телефона с сохранением пропорций; края обрезаются, их можно дотянуть панорамой/зумом."
                DisplayMode.Stretch -> "Stretch: растягивает изображение на весь экран без сохранения пропорций."
            },
            color = Muted,
            fontSize = 11.5.sp
        )

        SettingsLabel("Полноэкранный режим")
        SegmentedOptions(
            options = listOf(true to "Fullscreen", false to "С панелями"),
            selected = settings.fullscreen,
            onSelect = { fullscreen ->
                onSettingsChange(settings.copy(fullscreen = fullscreen))
            }
        )
        Text(
            "Fullscreen скрывает системные панели Android и максимально использует площадь экрана. HUD автоматически скрывается через 3 секунды бездействия; кнопка ▾/▸ скрывает и возвращает его, любое касание также показывает HUD.",
            color = Muted,
            fontSize = 11.5.sp
        )

        SettingsLabel("Режим управления")
        SegmentedOptions(
            options = TouchMode.values().map { it to it.title },
            selected = settings.touchMode,
            onSelect = { mode ->
                onSettingsChange(settings.copy(touchMode = mode))
            }
        )
        Text(
            if (settings.touchMode == TouchMode.Cursor) {
                "Курсор (как тачпад): свайп одним пальцем двигает настоящий курсор Windows относительно пальца, без прыжка в точку касания. Тап — ЛКМ в текущей позиции курсора, два пальца тап — ПКМ, удержание и свайп — перетаскивание. Два пальца: щипок — масштаб, свободные оси — панорама/прокрутка."
            } else {
                "Касание: тап — ЛКМ в точке, удержание — ПКМ, два пальца тап — ПКМ, три пальца — средняя кнопка. Два пальца: щипок — масштаб, свободные оси — панорама/прокрутка."
            },
            color = Muted,
            fontSize = 11.5.sp
        )

        Spacer(Modifier.size(4.dp))
        GlassButton(text = "Готово", onClick = onDismiss)
    }
}

@Composable
private fun NumberField(
    label: String,
    value: String,
    onValueChange: (String) -> Unit,
    modifier: Modifier = Modifier
) {
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier,
        singleLine = true,
        textStyle = TextStyle(color = Color.White, fontSize = 14.sp),
        cursorBrush = SolidColor(Accent),
        keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Number),
        decorationBox = { inner ->
            Box(
                Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp))
                    .background(Color(0x33FFFFFF)).padding(horizontal = 12.dp, vertical = 10.dp)
            ) {
                if (value.isEmpty()) {
                    Text(label, color = Muted, fontSize = 13.sp)
                }
                inner()
            }
        }
    )
}

@Composable
private fun SettingsLabel(text: String) {
    Text(
        text,
        color = Color(0xFFDCE6FF),
        fontSize = 12.5.sp,
        fontWeight = FontWeight.SemiBold
    )
}

@Composable
private fun <T> SegmentedOptions(
    options: List<Pair<T, String>>,
    selected: T,
    onSelect: (T) -> Unit
) {
    Row(
        Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
        horizontalArrangement = Arrangement.spacedBy(8.dp)
    ) {
        for ((value, label) in options) {
            ControlChip(
                text = label,
                active = value == selected,
                enabled = true,
                onClick = { onSelect(value) }
            )
        }
    }
}

@Composable
private fun ConnectionOverlay(session: Session, onClose: () -> Unit) {
    val state = session.state
    val failed = state is ConnectionState.Failed
    val wave by rememberInfiniteTransition(label = "remote-rings").animateFloat(
        0f, 1f, infiniteRepeatable(tween(2400, easing = LinearEasing)), label = "remote-wave"
    )
    Box(
        Modifier.fillMaxSize().background(Color(0xB3050A1E)),
        contentAlignment = Alignment.Center
    ) {
        Column(
            Modifier.padding(horizontal = 28.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(14.dp)
        ) {
            if (!failed) {
                Canvas(Modifier.size(132.dp)) {
                    val r = size.minDimension / 2
                    repeat(3) { index ->
                        val p = (wave + index / 3f) % 1f
                        drawCircle(Accent.copy(alpha = 1f - p), r * (0.3f + 0.7f * p), style = Stroke(2.dp.toPx()))
                    }
                    drawCircle(Accent.copy(alpha = 0.35f), r * 0.3f)
                }
            }
            Text(session.computer.name, color = Color.White, fontSize = 24.sp, fontWeight = FontWeight.Bold)
            Text(
                when (state) {
                    ConnectionState.Connecting -> "Подключение к компьютеру…"
                    is ConnectionState.Reconnecting ->
                        (state.reason?.takeIf { it.isNotBlank() } ?: "Связь прервана") +
                            "\nПопытка ${state.attempt}"

                    is ConnectionState.Failed -> state.reason
                    is ConnectionState.Connected -> ""
                },
                color = if (failed) Color(0xFFFFB3BE) else Muted,
                fontSize = 14.sp,
                textAlign = TextAlign.Center
            )
            GlassButton(
                text = if (failed) "Назад к устройствам" else "Отменить",
                onClick = onClose,
                modifier = Modifier.widthIn(max = 320.dp)
            )
        }
    }
}

@Composable
private fun ControlChip(text: String, active: Boolean, enabled: Boolean, onClick: () -> Unit) {
    val shape = RoundedCornerShape(50)
    Box(
        Modifier.clip(shape)
            .background(
                if (active) {
                    Brush.linearGradient(listOf(Color(0xB35B8CFF), Color(0xB37A4DFF)))
                } else {
                    Brush.linearGradient(listOf(Color(0x55A9B8FF), Color(0xCC161A3D)))
                }
            )
            .border(1.dp, if (active) Color(0xCCBFD0FF) else Color(0x66C4D1FF), shape)
            .pressable(enabled = enabled, onClick = onClick)
            .padding(horizontal = 14.dp, vertical = 10.dp)
    ) {
        Text(
            text,
            color = if (enabled) Color.White else Muted.copy(alpha = 0.55f),
            fontSize = 12.5.sp,
            fontWeight = FontWeight.SemiBold,
            maxLines = 1
        )
    }
}

@OptIn(ExperimentalComposeUiApi::class)
@Composable
private fun KeyboardPanel(
    text: String,
    onTextChange: (String) -> Unit,
    onKey: (Int) -> Unit
) {
    val focusRequester = remember { FocusRequester() }
    val keyboard = LocalSoftwareKeyboardController.current
    LaunchedEffect(Unit) {
        runCatching { focusRequester.requestFocus() }
        keyboard?.show()
    }
    GlassCard(Modifier.fillMaxWidth().widthIn(max = 560.dp), 20.dp) {
        Column(Modifier.padding(10.dp), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            BasicTextField(
                value = text,
                onValueChange = onTextChange,
                modifier = Modifier.fillMaxWidth().focusRequester(focusRequester),
                textStyle = TextStyle(color = Color.White, fontSize = 15.sp),
                cursorBrush = SolidColor(Accent),
                keyboardOptions = KeyboardOptions(
                    autoCorrectEnabled = false,
                    keyboardType = KeyboardType.Text,
                    imeAction = ImeAction.Default
                ),
                decorationBox = { inner ->
                    Box(
                        Modifier.fillMaxWidth().clip(RoundedCornerShape(12.dp))
                            .background(Color(0x33FFFFFF)).padding(horizontal = 12.dp, vertical = 10.dp)
                    ) {
                        if (text.isEmpty()) {
                            Text("Текст для ввода на компьютере…", color = Muted, fontSize = 14.sp)
                        }
                        inner()
                    }
                }
            )
            Row(
                Modifier.fillMaxWidth().horizontalScroll(rememberScrollState()),
                horizontalArrangement = Arrangement.spacedBy(6.dp)
            ) {
                val quickKeys = listOf(
                    "Esc" to VK_ESCAPE,
                    "Tab" to VK_TAB,
                    "Enter" to VK_RETURN,
                    "⌫" to VK_BACK,
                    "Del" to VK_DELETE,
                    "←" to VK_LEFT,
                    "↑" to VK_UP,
                    "↓" to VK_DOWN,
                    "→" to VK_RIGHT
                )
                for ((label, vk) in quickKeys) {
                    Box(
                        Modifier.clip(RoundedCornerShape(10.dp))
                            .background(Color(0x40FFFFFF))
                            .border(1.dp, Color(0x33C4D1FF), RoundedCornerShape(10.dp))
                            .pressable(onClick = {
                                onKey(vk)
                                // Возвращаем фокус в поле, чтобы экранная клавиатура не закрылась.
                                runCatching { focusRequester.requestFocus() }
                                keyboard?.show()
                            })
                            .padding(horizontal = 12.dp, vertical = 8.dp)
                    ) {
                        Text(label, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
                    }
                }
            }
        }
    }
}

private fun connectionHeadline(state: ConnectionState): String = when (state) {
    ConnectionState.Connecting -> "Подключение…"
    is ConnectionState.Connected -> {
        if (state.paused) {
            "Трансляция приостановлена"
        } else {
            val stats = formatStreamStats(
                StreamStats(fps = state.fps, bitrateKbps = state.bitrateKbps, pingMs = state.pingMs)
            )
            if (stats != null) "В эфире · $stats" else "В эфире"
        }
    }
    is ConnectionState.Reconnecting ->
        "Переподключение… попытка ${state.attempt}"

    is ConnectionState.Failed -> "Нет соединения"
}

private fun connectionColor(state: ConnectionState): Color = when (state) {
    is ConnectionState.Connected -> if (state.paused) Color(0xFFFFD9A0) else Online
    is ConnectionState.Failed -> Color(0xFFFFB3BE)
    else -> Color(0xFFB0C6FF)
}
