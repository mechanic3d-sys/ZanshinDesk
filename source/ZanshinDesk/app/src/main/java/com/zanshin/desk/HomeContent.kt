package com.zanshin.desk

import android.text.format.DateUtils
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp

fun lastActivity(computer: Computer): String = when {
    computer.isOnline -> "Активен сейчас"
    computer.lastConnectedAt != null -> "Подключались: " + DateUtils.getRelativeTimeSpanString(computer.lastConnectedAt)
    computer.lastSeen == null -> "Активности ещё не было"
    else -> "Был активен: " + DateUtils.getRelativeTimeSpanString(computer.lastSeen)
}

@Composable
fun ComputersContent(
    state: ComputersState,
    signedIn: Boolean,
    onRetry: () -> Unit,
    onConnect: (Computer) -> Unit,
    onAdd: () -> Unit,
    onDelete: (Computer) -> Unit
) {
    AnimatedContent(
        state,
        transitionSpec = { fadeIn(tween(350)) togetherWith fadeOut(tween(200)) },
        contentKey = { it::class }, // обновление данных не перезапускает анимацию
        label = "computers"
    ) { current ->
        Column(Modifier.fillMaxWidth(), Arrangement.spacedBy(16.dp), Alignment.CenterHorizontally) {
            when (current) {
                ComputersState.Loading -> {
                    CircularProgressIndicator(Modifier.padding(32.dp), color = Accent)
                    Text("Загружаем компьютеры…", color = Muted)
                }
                ComputersState.Empty -> EmptyComputers(signedIn, onAdd)
                is ComputersState.Content -> {
                    current.computers.forEachIndexed { i, pc ->
                        key(pc.id) {
                            ComputerCard(pc, i, onConnect = { onConnect(pc) }, onDelete = { onDelete(pc) })
                        }
                    }
                }
                is ComputersState.Error -> {
                    Text("Не удалось загрузить список", color = Color.White, fontSize = 18.sp)
                    Text(current.message, color = Muted, textAlign = TextAlign.Center)
                    GlassButton("Повторить", onRetry)
                }
            }
        }
    }
}

@Composable
private fun EmptyComputers(signedIn: Boolean, onAdd: () -> Unit) {
    var help by remember { mutableStateOf(false) }
    GlassCard(Modifier.fillMaxWidth()) {
        Column(Modifier.fillMaxWidth().padding(24.dp), Arrangement.spacedBy(14.dp), Alignment.CenterHorizontally) {
            Monitor(false)
            Text(
                "Здесь пока нет компьютеров", color = Color.White, fontSize = 19.sp,
                fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center
            )
            Text(
                "Подключите свой компьютер к ZanshinDesk, чтобы он появился здесь",
                color = Muted, textAlign = TextAlign.Center
            )
            if (!signedIn) Text("Вы не вошли в аккаунт", color = Muted, fontSize = 13.sp)
            GlassButton(if (signedIn) "Добавить компьютер" else "Войти и добавить компьютер", onAdd)
            GlassButton("Как это работает", onClick = { help = !help })
            AnimatedVisibility(help) {
                Text(
                    "1. Войдите через Яндекс, GitHub или почту в разделе «Аккаунт».\n" +
                        "2. Нажмите «Добавить» и получите одноразовый код.\n" +
                        "3. Введите код в ZanshinDesk Host на Windows и запустите его.\n\n" +
                        "После привязки компьютер появится здесь, а статус «В сети» будет обновляться автоматически.",
                    color = Muted
                )
            }
        }
    }
}
