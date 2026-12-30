package com.zanshin.desk

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Close
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.focus.FocusRequester
import androidx.compose.ui.focus.focusRequester
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalClipboardManager
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.window.Dialog
import androidx.compose.ui.window.DialogProperties
import java.util.Locale
import kotlinx.coroutines.delay

@Composable
private fun GlassDialog(
    onDismiss: () -> Unit,
    content: @Composable ColumnScope.() -> Unit
) {
    Dialog(
        onDismissRequest = onDismiss,
        properties = DialogProperties(usePlatformDefaultWidth = false)
    ) {
        Box(Modifier.fillMaxSize().padding(24.dp), contentAlignment = Alignment.Center) {
            GlassCard(Modifier.fillMaxWidth().widthIn(max = 420.dp), 28.dp) {
                Column(
                    Modifier.fillMaxWidth().verticalScroll(rememberScrollState()).padding(24.dp),
                    verticalArrangement = Arrangement.spacedBy(14.dp),
                    content = content
                )
            }
        }
    }
}

@Composable
fun PairingDialog(
    state: PairingUiState,
    onDismiss: () -> Unit,
    onRetry: () -> Unit
) {
    if (state is PairingUiState.Hidden) return

    GlassDialog(onDismiss = onDismiss) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                "Подключение компьютера",
                Modifier.weight(1f),
                color = Color.White,
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold
            )
            IconButton(onClick = onDismiss) {
                Icon(Icons.Rounded.Close, "Закрыть", tint = Muted)
            }
        }

        when (state) {
            PairingUiState.Hidden -> Unit
            PairingUiState.Loading -> {
                Box(Modifier.fillMaxWidth().padding(vertical = 20.dp), contentAlignment = Alignment.Center) {
                    CircularProgressIndicator(color = Accent)
                }
                Text(
                    "Создаём одноразовый код…",
                    Modifier.fillMaxWidth(),
                    color = Muted,
                    textAlign = TextAlign.Center
                )
            }
            is PairingUiState.Error -> {
                Text(state.message, color = Color(0xFFFFA6B4), textAlign = TextAlign.Center, modifier = Modifier.fillMaxWidth())
                GlassButton("Попробовать снова", onRetry)
                GlassButton("Закрыть", onDismiss)
            }
            is PairingUiState.Ready -> {
                val code = state.pairingCode
                var now by remember(code.expiresAt) { mutableLongStateOf(System.currentTimeMillis()) }
                var copied by remember(code.code) { mutableStateOf(false) }
                val clipboard = LocalClipboardManager.current

                LaunchedEffect(code.expiresAt) {
                    while (true) {
                        now = System.currentTimeMillis()
                        if (now >= code.expiresAt) break
                        delay(250)
                    }
                }
                LaunchedEffect(copied) {
                    if (copied) {
                        delay(1800)
                        copied = false
                    }
                }

                val remaining = code.expiresAt - now
                val expired = remaining <= 0
                val totalSeconds = ((remaining.coerceAtLeast(0) + 999) / 1000)
                val timer = String.format(Locale.US, "%02d:%02d", totalSeconds / 60, totalSeconds % 60)

                Text(
                    "Введите этот код в ZanshinDesk Host на Windows:",
                    color = Muted,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.fillMaxWidth()
                )
                GlassCard(Modifier.fillMaxWidth(), 18.dp) {
                    Text(
                        code.code,
                        Modifier.fillMaxWidth().padding(vertical = 20.dp, horizontal = 12.dp),
                        color = if (expired) Muted else Color.White,
                        fontSize = 34.sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = 3.sp,
                        textAlign = TextAlign.Center
                    )
                }
                Text(
                    if (expired) "Срок действия кода истёк" else "Код действует ещё $timer",
                    Modifier.fillMaxWidth(),
                    color = if (expired) Color(0xFFFFA6B4) else Online,
                    fontSize = 14.sp,
                    textAlign = TextAlign.Center
                )
                Text(
                    "Код одноразовый: его можно использовать только для одного компьютера и только до истечения срока.",
                    color = Muted,
                    fontSize = 13.sp,
                    textAlign = TextAlign.Center,
                    modifier = Modifier.fillMaxWidth()
                )
                if (expired) {
                    GlassButton("Получить новый код", onRetry)
                } else {
                    GlassButton(if (copied) "Код скопирован" else "Скопировать код", onClick = {
                        clipboard.setText(AnnotatedString(code.code))
                        copied = true
                    })
                }
                GlassButton("Закрыть", onDismiss)
            }
        }
    }
}

@Composable
fun DeleteDeviceDialog(
    state: DeleteDialogState?,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit
) {
    if (state == null) return

    GlassDialog(onDismiss = if (state.deleting) ({}) else onDismiss) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                "Удалить компьютер?",
                Modifier.weight(1f),
                color = Color.White,
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold
            )
            IconButton(onClick = onDismiss, enabled = !state.deleting) {
                Icon(Icons.Rounded.Close, "Закрыть", tint = Muted)
            }
        }
        Text(
            "Компьютер «${state.computer.name}» будет отвязан от аккаунта. Host потеряет доступ к серверу, и его нужно будет привязать заново.",
            color = Muted
        )
        if (state.error != null) {
            Text(state.error, color = Color(0xFFFFA6B4), fontSize = 14.sp)
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            GlassButton("Отмена", onDismiss, Modifier.weight(1f), enabled = !state.deleting)
            GlassButton(
                if (state.deleting) "Удаляем…" else "Удалить",
                onConfirm,
                Modifier.weight(1f),
                enabled = !state.deleting
            )
        }
    }
}

// ---------------------------------------------------------------------------
// 0.6.0: ввод email и одноразового кода, подтверждение отвязки способа входа
// ---------------------------------------------------------------------------

@Composable
fun GlassTextField(
    value: String,
    onValueChange: (String) -> Unit,
    placeholder: String,
    modifier: Modifier = Modifier,
    enabled: Boolean = true,
    textStyle: TextStyle = TextStyle(color = Color.White, fontSize = 16.sp),
    keyboardOptions: KeyboardOptions = KeyboardOptions.Default,
    keyboardActions: KeyboardActions = KeyboardActions.Default
) {
    val shape = RoundedCornerShape(16.dp)
    BasicTextField(
        value = value,
        onValueChange = onValueChange,
        modifier = modifier.fillMaxWidth(),
        enabled = enabled,
        singleLine = true,
        textStyle = textStyle,
        cursorBrush = SolidColor(Accent),
        keyboardOptions = keyboardOptions,
        keyboardActions = keyboardActions,
        decorationBox = { innerTextField ->
            Box(
                Modifier.fillMaxWidth().clip(shape)
                    .background(Color(0x3310163D))
                    .border(
                        1.dp,
                        Brush.linearGradient(listOf(Color(0x99A9B8FF), Color(0x44784CFF))),
                        shape
                    )
                    .padding(horizontal = 16.dp, vertical = 14.dp)
            ) {
                if (value.isEmpty()) {
                    Text(
                        placeholder,
                        Modifier.fillMaxWidth(),
                        color = Muted.copy(alpha = 0.7f),
                        fontSize = textStyle.fontSize,
                        textAlign = textStyle.textAlign ?: TextAlign.Start
                    )
                }
                innerTextField()
            }
        }
    )
}

private fun secondsUntil(targetMs: Long): Int {
    val remainingMs = targetMs - System.currentTimeMillis()
    return if (remainingMs <= 0L) 0 else ((remainingMs + 999L) / 1000L).toInt()
}

@Composable
fun EmailAuthDialog(
    state: EmailFlowState,
    onEmailChange: (String) -> Unit,
    onCodeChange: (String) -> Unit,
    onRequest: () -> Unit,
    onVerify: () -> Unit,
    onResend: () -> Unit,
    onBackToEmail: () -> Unit,
    onDismiss: () -> Unit
) {
    if (state is EmailFlowState.Hidden) return
    val busy = when (state) {
        is EmailFlowState.EnterEmail -> state.sending
        is EmailFlowState.EnterCode -> state.verifying || state.resending
        EmailFlowState.Hidden -> false
    }
    val mode = when (state) {
        is EmailFlowState.EnterEmail -> state.mode
        is EmailFlowState.EnterCode -> state.mode
        EmailFlowState.Hidden -> AuthMode.Login
    }
    val stepLabel = when (state) {
        is EmailFlowState.EnterEmail -> "Шаг 1 из 2 · адрес почты"
        is EmailFlowState.EnterCode -> "Шаг 2 из 2 · код из письма"
        EmailFlowState.Hidden -> ""
    }

    GlassDialog(onDismiss = { if (!busy) onDismiss() }) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(
                    if (mode == AuthMode.Link) "Привязать почту" else "Вход по почте",
                    color = Color.White,
                    fontSize = 20.sp,
                    fontWeight = FontWeight.Bold
                )
                Text(stepLabel, color = Muted, fontSize = 12.sp)
            }
            IconButton(onClick = onDismiss, enabled = !busy) {
                Icon(Icons.Rounded.Close, "Закрыть", tint = if (busy) Muted.copy(alpha = .5f) else Muted)
            }
        }

        when (state) {
            EmailFlowState.Hidden -> Unit

            is EmailFlowState.EnterEmail -> {
                Text(
                    if (state.mode == AuthMode.Link) {
                        "Отправим шестизначный код на этот адрес, чтобы подтвердить, что он принадлежит вам."
                    } else {
                        "Отправим шестизначный код на вашу почту. Он действует ограниченное время и подходит только для одного входа."
                    },
                    color = Muted
                )
                GlassTextField(
                    value = state.email,
                    onValueChange = onEmailChange,
                    placeholder = "name@example.com",
                    enabled = !state.sending,
                    keyboardOptions = KeyboardOptions(
                        keyboardType = KeyboardType.Email,
                        imeAction = ImeAction.Send
                    ),
                    keyboardActions = KeyboardActions(onSend = {
                        if (state.email.isNotBlank() && !state.sending) onRequest()
                    })
                )
                if (state.error != null) {
                    Text(state.error, color = Color(0xFFFFA6B4), fontSize = 14.sp)
                }
                GlassButton(
                    if (state.sending) "Отправляем код…" else "Получить код",
                    onRequest,
                    enabled = state.email.isNotBlank() && !state.sending,
                    loading = state.sending
                )
                GlassButton("Отмена", onDismiss, enabled = !state.sending)
                Text(
                    "Код придёт с адреса, указанного в настройках почтового сервера ZanshinDesk.",
                    color = Muted,
                    fontSize = 12.sp
                )
            }

            is EmailFlowState.EnterCode -> {
                val focusRequester = remember { FocusRequester() }
                LaunchedEffect(state.email) {
                    runCatching { focusRequester.requestFocus() }
                }
                val resendLeft by produceState(
                    initialValue = secondsUntil(state.resendAvailableAt),
                    key1 = state.resendAvailableAt
                ) {
                    while (true) {
                        val left = secondsUntil(state.resendAvailableAt)
                        value = left
                        if (left <= 0) break
                        delay(250)
                    }
                }
                Column(verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    Text("Мы отправили код на адрес", color = Muted, fontSize = 14.sp)
                    Text(state.email, color = Color.White, fontWeight = FontWeight.SemiBold)
                }
                GlassTextField(
                    value = state.code,
                    onValueChange = onCodeChange,
                    placeholder = "000000",
                    enabled = !state.verifying && !state.resending,
                    modifier = Modifier.focusRequester(focusRequester),
                    textStyle = TextStyle(
                        color = Color.White,
                        fontSize = 26.sp,
                        fontWeight = FontWeight.Bold,
                        letterSpacing = 8.sp,
                        textAlign = TextAlign.Center
                    ),
                    keyboardOptions = KeyboardOptions(
                        keyboardType = KeyboardType.Number,
                        imeAction = ImeAction.Done
                    ),
                    keyboardActions = KeyboardActions(onDone = {
                        if (state.code.length == 6 && !state.verifying && !state.resending) onVerify()
                    })
                )
                if (state.notice != null) {
                    Text(state.notice, color = Online, fontSize = 13.sp)
                }
                if (state.error != null) {
                    Text(state.error, color = Color(0xFFFFA6B4), fontSize = 14.sp)
                }
                GlassButton(
                    when {
                        state.verifying -> "Проверяем…"
                        state.mode == AuthMode.Link -> "Привязать почту"
                        else -> "Войти"
                    },
                    onVerify,
                    enabled = state.code.length == 6 && !state.verifying && !state.resending,
                    loading = state.verifying
                )
                GlassButton(
                    when {
                        state.resending -> "Отправляем новый код…"
                        resendLeft > 0 -> "Отправить код ещё раз через $resendLeft с"
                        else -> "Отправить код ещё раз"
                    },
                    onResend,
                    enabled = resendLeft <= 0 && !state.resending && !state.verifying,
                    loading = state.resending
                )
                GlassButton(
                    "Изменить адрес",
                    onBackToEmail,
                    enabled = !state.verifying && !state.resending
                )
                Text(
                    "Если код не пришёл, проверьте папку «Спам» или запросите новый код после окончания таймера.",
                    color = Muted,
                    fontSize = 12.sp
                )
            }
        }
    }
}

@Composable
fun UnlinkConfirmDialog(
    state: UnlinkDialogState?,
    onDismiss: () -> Unit,
    onConfirm: () -> Unit
) {
    if (state == null) return
    GlassDialog(onDismiss = if (state.unlinking) ({}) else onDismiss) {
        Row(Modifier.fillMaxWidth(), verticalAlignment = Alignment.CenterVertically) {
            Text(
                "Отвязать способ входа?",
                Modifier.weight(1f),
                color = Color.White,
                fontSize = 20.sp,
                fontWeight = FontWeight.Bold
            )
            IconButton(onClick = onDismiss, enabled = !state.unlinking) {
                Icon(Icons.Rounded.Close, "Закрыть", tint = Muted)
            }
        }
        Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            ProviderBadge(state.provider, 36.dp)
            Text(providerTitle(state.provider), color = Color.White, fontWeight = FontWeight.SemiBold)
        }
        Text(
            "Вы больше не сможете входить в аккаунт ZanshinDesk через «${providerTitle(state.provider)}». " +
                "Остальные способы входа и ваши компьютеры сохранятся.",
            color = Muted
        )
        if (state.error != null) {
            Text(state.error, color = Color(0xFFFFA6B4), fontSize = 14.sp)
        }
        Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(12.dp)) {
            GlassButton("Отмена", onDismiss, Modifier.weight(1f), enabled = !state.unlinking)
            GlassButton(
                if (state.unlinking) "Отвязываем…" else "Отвязать",
                onConfirm,
                Modifier.weight(1f),
                enabled = !state.unlinking,
                loading = state.unlinking
            )
        }
    }
}
