package com.zanshin.desk

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.content.pm.ActivityInfo
import android.os.SystemClock
import android.view.MotionEvent
import android.view.ViewGroup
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
import org.webrtc.SurfaceViewRenderer
import org.webrtc.VideoSink

private val ScreenBackground = Color(0xFF050818)
private val ControlBarGlass = Color(0xCC0C1233)

private class TimerHolder {
    var job: Job? = null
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
 *    в режиме «Курсор» свайп двигает курсор, тап — ЛКМ, удержание — ПКМ;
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
    val videoWidth = connectedState?.videoWidth
    val videoHeight = connectedState?.videoHeight
    val settings = viewerSettings

    var showSettings by remember { mutableStateOf(false) }

    var controlEnabled by remember { mutableStateOf(false) }
    var leftButtonDown by remember { mutableStateOf(false) }
    var keyboardOpen by remember { mutableStateOf(false) }
    var typedText by remember { mutableStateOf("") }
    var cursorPos by remember { mutableStateOf<NormalizedPoint?>(null) }
    var viewSize by remember { mutableStateOf(IntSize.Zero) }
    var viewport by remember { mutableStateOf(ViewportTransform()) }

    val sendControl by rememberUpdatedState(onSendControl)
    val attachRenderer by rememberUpdatedState(onAttachRenderer)
    val detachRenderer by rememberUpdatedState(onDetachRenderer)
    val latestLeftDown = rememberUpdatedState(leftButtonDown)
    val latestControlReady = rememberUpdatedState(controlReady)
    val density = LocalDensity.current
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current
    val scope = rememberCoroutineScope()
    val context = LocalContext.current
    val activity = remember(context) { context.findActivity() }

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

    // Явное закрытие: сначала отпускаем зажатую ЛКМ (пока DataChannel ещё
    // открыт), затем отключаемся. Это предотвращает «залипшую» кнопку мыши.
    fun closeConnection() {
        longPressTimer.job?.cancel()
        longPressTimer.job = null
        gestureEngine.cancel()
        if (leftButtonDown) {
            leftButtonDown = false
            if (controlReady) sendControl(controlMouseButton("left", "up"))
        }
        onClose()
    }

    BackHandler(onBack = { if (showSettings) showSettings = false else closeConnection() })

    // --- Полноэкранный режим: скрываем системные панели, возвращаем при выходе ---
    DisposableEffect(activity) {
        val window = activity?.window
        if (window != null) {
            val controller = WindowCompat.getInsetsController(window, window.decorView)
            controller.systemBarsBehavior =
                WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        }
        onDispose {
            if (window != null) {
                WindowCompat.getInsetsController(window, window.decorView)
                    .show(WindowInsetsCompat.Type.systemBars())
                activity.requestedOrientation = ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
            }
            longPressTimer.job?.cancel()
            gestureEngine.cancel()
            if (latestLeftDown.value && latestControlReady.value) {
                sendControl(controlMouseButton("left", "up"))
            }
        }
    }

    LaunchedEffect(settings.orientation, activity) {
        if (activity != null) {
            activity.requestedOrientation = when (settings.orientation) {
                ScreenOrientation.Auto -> ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED
                ScreenOrientation.Portrait -> ActivityInfo.SCREEN_ORIENTATION_PORTRAIT
                ScreenOrientation.Landscape -> ActivityInfo.SCREEN_ORIENTATION_LANDSCAPE
            }
            val window = activity.window
            WindowCompat.getInsetsController(window, window.decorView)
                .hide(WindowInsetsCompat.Type.systemBars())
        }
    }

    // Сброс временных состояний при обрыве связи или закрытии канала управления.
    LaunchedEffect(connected, controlReady, controlEnabled) {
        if (!connected || !controlReady || !controlEnabled) {
            if (leftButtonDown) {
                leftButtonDown = false
                if (connected && controlReady && controlEnabled) {
                    sendControl(controlMouseButton("left", "up"))
                }
            }
            keyboardOpen = false
            longPressTimer.job?.cancel()
            gestureEngine.cancel()
        }
        if (!connected) {
            cursorPos = null
            viewport = ViewportTransform()
        }
    }
    LaunchedEffect(keyboardOpen) {
        if (!keyboardOpen) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }
    LaunchedEffect(videoWidth, videoHeight, viewSize) {
        if (viewSize.width > 0 && viewSize.height > 0) {
            viewport = clampViewport(
                viewport,
                viewSize.width.toFloat(),
                viewSize.height.toFloat(),
                videoWidth,
                videoHeight
            )
        }
    }

    fun currentNormalized(x: Float, y: Float): NormalizedPoint? {
        if (viewSize.width <= 0 || viewSize.height <= 0) return null
        return mapTouchToNormalizedWithViewport(
            x, y,
            viewSize.width.toFloat(), viewSize.height.toFloat(),
            videoWidth, videoHeight, viewport
        )
    }

    fun sendButtonTap(button: String, point: NormalizedPoint?) {
        if (point != null) {
            cursorPos = point
            sendControl(controlMouseButton(button, "tap", point.x, point.y))
        } else {
            val fallback = cursorPos
            if (fallback != null) {
                sendControl(controlMouseButton(button, "tap", fallback.x, fallback.y))
            } else {
                sendControl(controlMouseButton(button, "tap"))
            }
        }
    }

    fun handleEffects(effects: List<GestureEffect>) {
        if (effects.isEmpty()) return
        val vw = viewSize.width.toFloat()
        val vh = viewSize.height.toFloat()
        for (effect in effects) {
            when (effect) {
                is GestureEffect.CursorMove -> {
                    if (!controlReady) continue
                    val delta = cursorDeltaToNormalized(
                        effect.dx, effect.dy, vw, vh, videoWidth, videoHeight, viewport
                    ) ?: continue
                    val base = cursorPos ?: NormalizedPoint(0.5f, 0.5f)
                    val next = NormalizedPoint(
                        (base.x + delta.x).coerceIn(0f, 1f),
                        (base.y + delta.y).coerceIn(0f, 1f)
                    )
                    cursorPos = next
                    sendControl(controlMouseMove(next.x, next.y))
                }

                is GestureEffect.Tap -> {
                    if (!controlReady) continue
                    val point = currentNormalized(effect.x, effect.y) ?: continue
                    if (leftButtonDown && effect.button == "left") {
                        // Тап при зажатой ЛКМ отпускает кнопку.
                        leftButtonDown = false
                        sendControl(controlMouseButton("left", "up"))
                    } else if (!leftButtonDown) {
                        sendButtonTap(effect.button, point)
                    }
                }

                is GestureEffect.ClickAtCursor -> {
                    if (!controlReady) continue
                    if (leftButtonDown && effect.button == "left") {
                        leftButtonDown = false
                        sendControl(controlMouseButton("left", "up"))
                    } else if (!leftButtonDown) {
                        sendButtonTap(effect.button, null)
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
                        vw, vh, videoWidth, videoHeight
                    )
                }

                is GestureEffect.Pan -> {
                    if (vw <= 0f || vh <= 0f) continue
                    viewport = panViewport(
                        viewport, effect.dx, effect.dy, vw, vh, videoWidth, videoHeight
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
            val effects = gestureEngine.update(
                samples = samples,
                nowMs = event.eventTime,
                controlEnabled = controlEnabled,
                touchMode = settings.touchMode,
                canPanViewport = viewport.isZoomed
            )
            handleEffects(effects)
            true
        }

    Box(Modifier.fillMaxSize().background(ScreenBackground).clipToBounds()) {
        // --- Видео: SurfaceViewRenderer + аппаратный декодер WebRTC ---
        AndroidView(
            factory = { ctx ->
                SurfaceViewRenderer(ctx).apply {
                    init(WebRtcEngine.eglContext(ctx), null)
                    setScalingType(RendererCommon.ScalingType.SCALE_ASPECT_FIT)
                    setEnableHardwareScaler(true)
                    setMirror(false)
                    setKeepScreenOn(true)
                    layoutParams = ViewGroup.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT,
                        ViewGroup.LayoutParams.MATCH_PARENT
                    )
                    attachRenderer(this)
                }
            },
            update = { renderer ->
                renderer.setKeepScreenOn(true)
                // SurfaceView — отдельная поверхность, поэтому масштаб/сдвиг
                // применяем к самому View (пивот по умолчанию — центр).
                renderer.scaleX = viewport.scale
                renderer.scaleY = viewport.scale
                renderer.translationX = viewport.offsetX
                renderer.translationY = viewport.offsetY
            },
            onRelease = { renderer ->
                detachRenderer(renderer)
                runCatching { renderer.release() }
            },
            modifier = Modifier.fillMaxSize()
        )

        // --- Сенсорный слой: жесты управления поверх видео ---
        Box(touchModifier)

        // --- Локальный курсор: показывает, куда ушёл последний mouse_move ---
        val cursor = cursorPos
        if (connected && cursor != null && viewSize != IntSize.Zero) {
            Canvas(Modifier.fillMaxSize()) {
                val point = mapNormalizedToViewWithViewport(
                    cursor, size.width, size.height, videoWidth, videoHeight, viewport
                ) ?: return@Canvas
                val center = Offset(point.x, point.y)
                val radius = 9.dp.toPx()
                drawCircle(Color.Black.copy(alpha = 0.35f), radius + 2.dp.toPx(), center)
                drawCircle(Color.White.copy(alpha = 0.92f), radius, center, style = Stroke(2.2.dp.toPx()))
                drawCircle(Color.White.copy(alpha = 0.95f), 2.8.dp.toPx(), center)
            }
        }

        // --- Экран ожидания/переподключения/ошибки ---
        if (!connected) {
            ConnectionOverlay(session = session, onClose = ::closeConnection)
        }

        // --- Плашка «трансляция приостановлена на компьютере» ---
        val pausedByHost = connectedState?.paused == true
        AnimatedVisibility(
            visible = pausedByHost && !showSettings,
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

        // --- Верхняя панель: назад, имя компьютера, статистика, настройки ---
        // Прозрачный блокиратор: тапы по имени компьютера/фону шапки не должны
        // проваливаться в удалённый рабочий стол.
        Box(
            Modifier
                .align(Alignment.TopStart)
                .fillMaxWidth()
                .statusBarsPadding()
                .height(76.dp)
                .pointerInteropFilter { true }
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
                    .pressable(onClick = ::closeConnection),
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
                    onViewerSettingsChange(settings.copy(statsVisible = !settings.statsVisible))
                }
            )
            Spacer(Modifier.width(8.dp))
            TopRoundButton(
                label = "⚙",
                active = showSettings,
                onClick = { showSettings = true }
            )
        }

        if (settings.statsVisible && connectedState != null && !showSettings) {
            StreamStatsOverlay(
                state = connectedState,
                modifier = Modifier
                    .align(Alignment.TopEnd)
                    .statusBarsPadding()
                    .padding(top = 76.dp, end = 12.dp)
                    .pointerInteropFilter { true }
            )
        }

        // --- Нижняя панель управления (только при активном соединении) ---
        if (connected) {
            Box(
                Modifier.align(Alignment.BottomCenter).fillMaxWidth(),
                contentAlignment = Alignment.BottomCenter
            ) {
            // Блокиратор фона панели: клики между чипами и по подсказке не
            // должны нажимать на удалённый рабочий стол под панелью.
            Box(Modifier.matchParentSize().pointerInteropFilter { true })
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
                                val next = !controlEnabled
                                controlEnabled = next
                                longPressTimer.job?.cancel()
                                gestureEngine.cancel()
                                if (!next) {
                                    if (leftButtonDown) {
                                        leftButtonDown = false
                                        if (controlReady) {
                                            sendControl(controlMouseButton("left", "up"))
                                        }
                                    }
                                    keyboardOpen = false
                                }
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
                                        val nextMode = if (settings.touchMode == TouchMode.Direct) {
                                            TouchMode.Cursor
                                        } else {
                                            TouchMode.Direct
                                        }
                                        longPressTimer.job?.cancel()
                                        gestureEngine.cancel()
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
                                        if (leftButtonDown) {
                                            leftButtonDown = false
                                            sendControl(controlMouseButton("left", "up"))
                                        } else {
                                            val p = cursorPos
                                            sendControl(controlMouseButton("left", "down", p?.x, p?.y))
                                            leftButtonDown = true
                                        }
                                    }
                                )
                                ControlChip(
                                    text = "Клавиатура",
                                    active = keyboardOpen,
                                    enabled = controlReady,
                                    onClick = {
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
                                onClick = { viewport = ViewportTransform() }
                            )
                        }
                    }
                }
                if (controlEnabled && controlReady && !keyboardOpen) {
                    Text(
                        if (settings.touchMode == TouchMode.Cursor) {
                            "Свайп — курсор · тап — ЛКМ · удержание — ПКМ · 2 пальца — прокрутка/масштаб"
                        } else {
                            "Тап — клик · удержание — ПКМ · 2 пальца — прокрутка/масштаб · 3 — средняя кнопка"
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
                    onSettingsChange = onViewerSettingsChange,
                    onDismiss = { showSettings = false }
                )
            }
        }
    }
}

@Composable
private fun TopRoundButton(label: String, active: Boolean, onClick: () -> Unit) {
    val shape = CircleShape
    Box(
        Modifier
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
    modifier: Modifier = Modifier
) {
    val rows = buildList {
        add("Разрешение" to "${state.videoWidth ?: "—"}×${state.videoHeight ?: "—"}")
        val fpsText = buildString {
            append(state.fps?.toString() ?: "—")
            if (state.targetFps != null) append(" / ${state.targetFps}")
        }
        add("FPS (факт / цель)" to fpsText)
        val bitrateText = buildString {
            append(state.bitrateKbps?.let { formatBitrate(it) } ?: "—")
            if (state.targetBitrateKbps != null) {
                append(" / ${formatBitrate(state.targetBitrateKbps)}")
            }
        }
        add("Битрейт (факт / цель)" to bitrateText)
        add("Задержка (RTT)" to (state.pingMs?.let { "$it мс" } ?: "—"))
        add("Джиттер" to (state.jitterMs?.let { "$it мс" } ?: "—"))
        add("Декодировано кадров" to (state.framesDecoded?.toString() ?: "—"))
        add("Пропущено кадров" to (state.framesDropped?.toString() ?: "—"))
        add("Потеряно пакетов" to (state.packetsLost?.toString() ?: "—"))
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
            Modifier.padding(horizontal = 14.dp, vertical = 12.dp),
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
    onSettingsChange: (ViewerSettings) -> Unit,
    onDismiss: () -> Unit
) {
    val stream = settings.stream
    var draftBitrate by remember(stream.manualBitrateMbps, stream.autoBitrate) {
        mutableStateOf(stream.manualBitrateMbps)
    }
    Column(
        Modifier
            .fillMaxWidth()
            .verticalScroll(rememberScrollState())
            .navigationBarsPadding()
            .padding(horizontal = 20.dp)
            .padding(bottom = 24.dp),
        verticalArrangement = Arrangement.spacedBy(12.dp)
    ) {
        Text("Качество трансляции", color = Color.White, fontSize = 20.sp, fontWeight = FontWeight.Bold)
        Text(
            "Изменения применяются на лету и сохраняются на устройстве.",
            color = Muted,
            fontSize = 12.sp
        )

        SettingsLabel("Частота кадров")
        SegmentedOptions(
            options = listOf(30 to "30 FPS", 60 to "60 FPS"),
            selected = if (stream.fps >= 45) 60 else 30,
            onSelect = { fps ->
                onSettingsChange(settings.copy(stream = stream.copy(fps = fps)))
            }
        )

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
                "Курсор: свайп двигает курсор (как тачпад), тап — ЛКМ, удержание — ПКМ."
            } else {
                "Касание: тап — ЛКМ в точке, удержание — ПКМ. Два пальца масштабируют и панорамируют."
            },
            color = Muted,
            fontSize = 11.5.sp
        )

        Spacer(Modifier.size(4.dp))
        GlassButton(text = "Готово", onClick = onDismiss)
    }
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
