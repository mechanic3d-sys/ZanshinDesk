package com.zanshin.desk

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
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.gestures.detectDragGestures
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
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
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.rounded.ArrowBack
import androidx.compose.material3.Icon
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.ExperimentalComposeUiApi
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.input.pointer.PointerEventPass
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.onSizeChanged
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
import kotlin.math.abs
import org.webrtc.RendererCommon
import org.webrtc.SurfaceViewRenderer
import org.webrtc.VideoSink

private val ScreenBackground = Color(0xFF050818)
private val ControlBarGlass = Color(0xCC0C1233)

/**
 * Полноэкранный удалённый рабочий стол: WebRTC-видео (аппаратное
 * декодирование MediaCodec, масштабирование с сохранением пропорций),
 * компактные Liquid Glass оверлеи статуса и управление мышью/клавиатурой
 * через DataChannel `control`.
 *
 * Жесты в режиме управления:
 *  - тап — левый клик в точке касания;
 *  - удержание — правый клик;
 *  - свайп одним пальцем — перемещение курсора (а с «Зажать ЛКМ» — перетаскивание);
 *  - два пальца — прокрутка колесом;
 *  - три пальца (короткий тап) — средняя кнопка.
 */
@OptIn(ExperimentalComposeUiApi::class)
@Composable
fun ConnectionScreen(
    session: Session,
    controlReady: Boolean,
    onClose: () -> Unit,
    onAttachRenderer: (VideoSink) -> Unit,
    onDetachRenderer: (VideoSink) -> Unit,
    onSendControl: (String) -> Boolean
) {
    BackHandler(onBack = onClose)

    val state = session.state
    val connectedState = state as? ConnectionState.Connected
    val connected = connectedState != null
    val videoWidth = connectedState?.videoWidth
    val videoHeight = connectedState?.videoHeight

    var controlEnabled by remember { mutableStateOf(false) }
    var leftButtonDown by remember { mutableStateOf(false) }
    var keyboardOpen by remember { mutableStateOf(false) }
    var typedText by remember { mutableStateOf("") }
    var cursorPos by remember { mutableStateOf<NormalizedPoint?>(null) }
    var viewSize by remember { mutableStateOf(IntSize.Zero) }

    val sendControl by rememberUpdatedState(onSendControl)
    val attachRenderer by rememberUpdatedState(onAttachRenderer)
    val detachRenderer by rememberUpdatedState(onDetachRenderer)
    val density = LocalDensity.current
    val focusManager = LocalFocusManager.current
    val keyboard = LocalSoftwareKeyboardController.current

    // Сброс временных состояний при обрыве связи или закрытии канала управления.
    LaunchedEffect(connected, controlReady) {
        if (!connected) {
            leftButtonDown = false
            keyboardOpen = false
        }
        if (!controlReady) {
            leftButtonDown = false
        }
    }
    LaunchedEffect(keyboardOpen) {
        if (!keyboardOpen) {
            focusManager.clearFocus()
            keyboard?.hide()
        }
    }

    fun sendPointMove(point: NormalizedPoint) {
        cursorPos = point
        sendControl(controlMouseMove(point.x, point.y))
    }

    Box(Modifier.fillMaxSize().background(ScreenBackground)) {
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
            update = { renderer -> renderer.setKeepScreenOn(true) },
            onRelease = { renderer ->
                detachRenderer(renderer)
                runCatching { renderer.release() }
            },
            modifier = Modifier.fillMaxSize()
        )

        // --- Сенсорный слой: жесты управления поверх видео ---
        val touchModifier = Modifier.fillMaxSize().onSizeChanged { viewSize = it }
        Box(
            touchModifier
                // 1) Тап = левый клик, удержание = правый клик.
                .pointerInput(controlEnabled, connected, controlReady, videoWidth, videoHeight, viewSize, leftButtonDown) {
                    if (!controlEnabled || !connected || !controlReady) return@pointerInput
                    val vw = viewSize.width.toFloat()
                    val vh = viewSize.height.toFloat()
                    detectTapGestures(
                        onTap = { position ->
                            val point = mapTouchToNormalized(position.x, position.y, vw, vh, videoWidth, videoHeight)
                                ?: return@detectTapGestures
                            if (leftButtonDown) {
                                // Тап при зажатой ЛКМ отпускает кнопку.
                                leftButtonDown = false
                                sendControl(controlMouseButton("left", "up"))
                            } else {
                                cursorPos = point
                                sendControl(controlMouseButton("left", "tap", point.x, point.y))
                            }
                        },
                        onLongPress = { position ->
                            if (leftButtonDown) return@detectTapGestures
                            val point = mapTouchToNormalized(position.x, position.y, vw, vh, videoWidth, videoHeight)
                                ?: return@detectTapGestures
                            cursorPos = point
                            sendControl(controlMouseButton("right", "tap", point.x, point.y))
                        }
                    )
                }
                // 2) Свайп одним пальцем = перемещение курсора.
                .pointerInput(controlEnabled, connected, controlReady, videoWidth, videoHeight, viewSize) {
                    if (!controlEnabled || !connected || !controlReady) return@pointerInput
                    val vw = viewSize.width.toFloat()
                    val vh = viewSize.height.toFloat()
                    var lastSent: NormalizedPoint? = null
                    fun moveTo(position: Offset) {
                        val point = mapTouchToNormalized(position.x, position.y, vw, vh, videoWidth, videoHeight) ?: return
                        val previous = lastSent
                        if (previous != null &&
                            abs(previous.x - point.x) < 0.0006f &&
                            abs(previous.y - point.y) < 0.0006f
                        ) return
                        lastSent = point
                        cursorPos = point
                        sendControl(controlMouseMove(point.x, point.y))
                    }
                    detectDragGestures(
                        onDragStart = { position -> moveTo(position) },
                        onDragEnd = { lastSent = null },
                        onDragCancel = { lastSent = null },
                        onDrag = { change, _ ->
                            change.consume()
                            moveTo(change.position)
                        }
                    )
                }
                // 3) Два пальца = прокрутка, три пальца (короткий тап) = средняя кнопка.
                .pointerInput(controlEnabled, connected, controlReady, videoWidth, videoHeight, viewSize) {
                    if (!controlEnabled || !connected || !controlReady) return@pointerInput
                    val stepPx = with(density) { 48.dp.toPx() }
                    val tapSlopPx = with(density) { 24.dp.toPx() }
                    awaitEachGesture {
                        awaitFirstDown(requireUnconsumed = false, pass = PointerEventPass.Initial)
                        val wheel = WheelAccumulator(stepPx)
                        var lastCentroid: Offset? = null
                        var maxPointers = 1
                        var totalMove = 0f
                        var multiTouch = false
                        while (true) {
                            val event = awaitPointerEvent(PointerEventPass.Initial)
                            val pressed = event.changes.filter { it.pressed }
                            if (pressed.isEmpty()) break
                            if (pressed.size >= 2) {
                                multiTouch = true
                                maxPointers = maxOf(maxPointers, pressed.size)
                                // Забираем события, чтобы тап/свайп не сработали как одиночный палец.
                                pressed.forEach { it.consume() }
                                val centroid = pressed.fold(Offset.Zero) { acc, change -> acc + change.position } /
                                    pressed.size.toFloat()
                                val previous = lastCentroid
                                if (previous != null) {
                                    val dy = centroid.y - previous.y
                                    totalMove += abs(dy)
                                    val notches = wheel.add(dy)
                                    if (notches != 0) sendControl(controlMouseWheel(notches.toFloat()))
                                }
                                lastCentroid = centroid
                            }
                        }
                        if (multiTouch && maxPointers >= 3 && totalMove < tapSlopPx) {
                            sendControl(controlMouseButton("middle", "tap"))
                        }
                    }
                }
        )

        // --- Локальный курсор: показывает, куда ушёл последний mouse_move ---
        val cursor = cursorPos
        if (controlEnabled && connected && cursor != null && viewSize != IntSize.Zero) {
            Canvas(Modifier.fillMaxSize()) {
                val point = mapNormalizedToView(
                    cursor, size.width, size.height, videoWidth, videoHeight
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
            ConnectionOverlay(session = session, onClose = onClose)
        }

        // --- Плашка «трансляция приостановлена на компьютере» ---
        val pausedByHost = connectedState?.paused == true
        AnimatedVisibility(
            visible = pausedByHost,
            enter = fadeIn(tween(220)),
            exit = fadeOut(tween(180)),
            modifier = Modifier.align(Alignment.TopCenter).statusBarsPadding().padding(top = 78.dp)
        ) {
            GlassCard(Modifier, 50.dp) {
                Text(
                    "Трансляция приостановлена на компьютере",
                    Modifier.padding(horizontal = 16.dp, vertical = 9.dp),
                    color = Color(0xFFDCE6FF),
                    fontSize = 12.5.sp,
                    fontWeight = FontWeight.SemiBold
                )
            }
        }

        // --- Верхняя панель: назад, имя компьютера, статус и метрики ---
        Row(
            Modifier.align(Alignment.TopStart).fillMaxWidth().statusBarsPadding().padding(12.dp),
            verticalAlignment = Alignment.CenterVertically
        ) {
            Box(
                Modifier.size(42.dp)
                    .clip(CircleShape)
                    .background(ControlBarGlass)
                    .border(1.dp, Brush.linearGradient(listOf(Color(0x99C4D1FF), Color(0x66806BFF))), CircleShape)
                    .pressable(onClick = onClose),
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
        }

        // --- Нижняя панель управления (только при активном соединении) ---
        if (connected) {
            Column(
                Modifier.align(Alignment.BottomCenter).fillMaxWidth().navigationBarsPadding().imePadding()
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
                Row(
                    horizontalArrangement = Arrangement.spacedBy(8.dp),
                    verticalAlignment = Alignment.CenterVertically
                ) {
                    ControlChip(
                        text = if (controlEnabled) "Управление вкл." else "Управление",
                        active = controlEnabled,
                        enabled = controlReady,
                        onClick = {
                            val next = !controlEnabled
                            controlEnabled = next
                            if (!next) {
                                if (leftButtonDown) {
                                    leftButtonDown = false
                                    sendControl(controlMouseButton("left", "up"))
                                }
                                keyboardOpen = false
                            }
                        }
                    )
                    AnimatedVisibility(visible = controlEnabled, enter = fadeIn(tween(160)), exit = fadeOut(tween(120))) {
                        Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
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
                }
                if (controlEnabled && controlReady && !keyboardOpen) {
                    Text(
                        "Тап — клик · удержание — ПКМ · свайп — курсор · два пальца — прокрутка",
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
                }
            }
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
