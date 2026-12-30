package com.zanshin.desk

import androidx.compose.animation.*
import androidx.compose.animation.core.*
import androidx.compose.foundation.*
import androidx.compose.foundation.interaction.*
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.*
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.*
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.*
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.*
import androidx.compose.ui.graphics.*
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.*
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.*

val Accent = Color(0xFF5B8CFF)
val Muted = Color(0xFF9198BD)
val Online = Color(0xFF7DF08A)

@Composable
fun Modifier.pressable(enabled: Boolean = true, onClick: () -> Unit): Modifier {
    val source = remember { MutableInteractionSource() }
    val pressed by source.collectIsPressedAsState()
    val scale by animateFloatAsState(if (pressed) 0.95f else 1f, tween(140), label = "press")
    return graphicsLayer { scaleX = scale; scaleY = scale }
        .clickable(source, null, enabled = enabled, onClick = onClick)
}

@Composable
fun GlassCard(modifier: Modifier = Modifier, radius: Dp = 24.dp, content: @Composable BoxScope.() -> Unit) {
    val shape = RoundedCornerShape(radius)
    Box(
        modifier.clip(shape)
            .background(Brush.linearGradient(listOf(Color(0x40A9B8FF), Color(0x80161A3D), Color(0x33784CFF))))
            .border(1.dp, Brush.linearGradient(listOf(Color(0x99C4D1FF), Color(0x14FFFFFF), Color(0x66806BFF))), shape),
        content = content
    )
}

@Composable
fun GlassButton(
    text: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier.fillMaxWidth(),
    enabled: Boolean = true,
    loading: Boolean = false
) {
    val active = enabled && !loading
    GlassCard(modifier.pressable(enabled = active, onClick = onClick).graphicsLayer { alpha = if (enabled) 1f else 0.55f }, 18.dp) {
        Row(
            Modifier.align(Alignment.Center).padding(16.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            if (loading) {
                CircularProgressIndicator(Modifier.size(18.dp), color = Color.White, strokeWidth = 2.dp)
            }
            Text(text, color = Color.White, fontWeight = FontWeight.SemiBold, textAlign = TextAlign.Center)
        }
    }
}

/**
 * Кнопка способа входа в стиле Liquid Glass: цветной бейдж провайдера,
 * заголовок и необязательная подпись. Не использует стандартные Material-формы.
 */
@Composable
fun GlassActionButton(
    text: String,
    provider: String,
    onClick: () -> Unit,
    modifier: Modifier = Modifier.fillMaxWidth(),
    enabled: Boolean = true,
    loading: Boolean = false,
    subtitle: String? = null
) {
    val active = enabled && !loading
    GlassCard(modifier.pressable(enabled = active, onClick = onClick).graphicsLayer { alpha = if (enabled) 1f else 0.5f }, 20.dp) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 14.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(14.dp)
        ) {
            Box(Modifier.size(40.dp), contentAlignment = Alignment.Center) {
                if (loading) {
                    CircularProgressIndicator(Modifier.size(22.dp), color = Accent, strokeWidth = 2.5.dp)
                } else {
                    ProviderBadge(provider, 40.dp)
                }
            }
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                Text(text, color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 16.sp)
                if (!subtitle.isNullOrBlank()) {
                    Text(subtitle, color = Muted, fontSize = 12.sp, lineHeight = 16.sp)
                }
            }
            Icon(Icons.Rounded.KeyboardArrowRight, null, tint = if (enabled) Color(0xFFB0C6FF) else Muted.copy(alpha = .5f))
        }
    }
}

fun providerBadge(provider: String): String = when (provider) {
    "yandex" -> "Я"
    "github" -> "GH"
    "email" -> "@"
    "google" -> "G"
    else -> provider.take(1).uppercase()
}

fun providerBadgeColors(provider: String): List<Color> = when (provider) {
    "yandex" -> listOf(Color(0xFFFF6A4D), Color(0xFFD62F2F))
    "github" -> listOf(Color(0xFF9B86FF), Color(0xFF4E3BC4))
    "email" -> listOf(Color(0xFF46CBFF), Color(0xFF3C6BFF))
    "google" -> listOf(Color(0xFF5B8CFF), Color(0xFF9A5BFF))
    else -> listOf(Accent, Color(0xFF6B3FD4))
}

@Composable
fun ProviderBadge(provider: String, size: Dp) {
    Box(
        Modifier.size(size).clip(CircleShape)
            .background(Brush.linearGradient(providerBadgeColors(provider)))
            .border(1.dp, Color.White.copy(alpha = 0.28f), CircleShape),
        contentAlignment = Alignment.Center
    ) {
        Text(
            providerBadge(provider),
            color = Color.White,
            fontWeight = FontWeight.Bold,
            fontSize = if (providerBadge(provider).length > 1) (size.value * 0.32f).sp else (size.value * 0.44f).sp
        )
    }
}

@Composable
fun GlassPillButton(text: String, icon: androidx.compose.ui.graphics.vector.ImageVector, onClick: () -> Unit) {
    GlassCard(Modifier.pressable(onClick = onClick), 16.dp) {
        Row(
            Modifier.padding(horizontal = 12.dp, vertical = 8.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(6.dp)
        ) {
            Icon(icon, null, Modifier.size(18.dp), tint = Color.White)
            Text(text, color = Color.White, fontSize = 13.sp, fontWeight = FontWeight.SemiBold)
        }
    }
}

@Composable
fun OnlineIndicator(online: Boolean) {
    val pulse by rememberInfiniteTransition(label = "dot").animateFloat(
        0.1f, 0.45f, infiniteRepeatable(tween(1400), RepeatMode.Reverse), label = "alpha"
    )
    val color = if (online) Online else Muted
    Row(verticalAlignment = Alignment.CenterVertically) {
        Canvas(Modifier.size(16.dp)) {
            if (online) drawCircle(color.copy(alpha = pulse))
            drawCircle(color, size.minDimension / 4)
        }
        Text(if (online) "  В сети" else "  Не в сети", color = color, fontSize = 15.sp)
    }
}

@Composable
fun Monitor(online: Boolean) = Canvas(Modifier.size(84.dp, 66.dp)) {
    val w = size.width
    val h = size.height
    val colors = if (online) listOf(Color(0xFF4A86FF), Color(0xFF121A5C)) else listOf(Color(0xFF8A52FF), Color(0xFF1C1250))
    drawRoundRect(Brush.linearGradient(colors), size = Size(w, h * .76f), cornerRadius = CornerRadius(6.dp.toPx()))
    drawRect(Color(0xFF39406E), Offset(w * .42f, h * .76f), Size(w * .16f, h * .18f))
    drawRoundRect(Color(0xFF59619A), Offset(w * .25f, h * .92f), Size(w * .5f, h * .08f), CornerRadius(4.dp.toPx()))
}

@Composable
fun ComputerCard(computer: Computer, index: Int, onConnect: () -> Unit, onDelete: () -> Unit) {
    val name = computer.name
    val online = computer.isOnline
    val appear = remember { Animatable(0f) }
    LaunchedEffect(Unit) { appear.animateTo(1f, tween(600, index * 120, FastOutSlowInEasing)) }
    GlassCard(Modifier.fillMaxWidth().graphicsLayer {
        alpha = appear.value
        translationY = (1 - appear.value) * 32.dp.toPx()
    }) {
        Row(Modifier.padding(18.dp), verticalAlignment = Alignment.CenterVertically) {
            Monitor(online)
            Column(Modifier.padding(start = 16.dp).weight(1f), Arrangement.spacedBy(7.dp)) {
                Text(name, color = Color.White, fontSize = 18.sp, fontWeight = FontWeight.SemiBold)
                Text(computer.platform, color = Muted, fontSize = 13.sp)
                OnlineIndicator(online)
                Text(lastActivity(computer), color = Muted, fontSize = 12.sp)
            }
            Column(
                horizontalAlignment = Alignment.CenterHorizontally,
                verticalArrangement = Arrangement.spacedBy(4.dp)
            ) {
                val fill = if (online) listOf(Color(0xCC5B8CFF), Color(0x44304BB0)) else listOf(Color(0x18FFFFFF), Color(0x0CFFFFFF))
                Box(
                    Modifier.size(54.dp).pressable(online, onConnect).clip(CircleShape)
                        .background(Brush.radialGradient(fill))
                        .border(1.dp, if (online) Accent else Muted.copy(alpha = .3f), CircleShape),
                    Alignment.Center
                ) { Icon(Icons.Rounded.PlayArrow, "Подключиться: $name", tint = if (online) Color.White else Muted) }
                Box(
                    Modifier.size(34.dp).pressable(onClick = onDelete).clip(CircleShape),
                    Alignment.Center
                ) { Icon(Icons.Rounded.Delete, "Удалить компьютер: $name", Modifier.size(18.dp), tint = Muted) }
            }
        }
    }
}

/**
 * Маленький, но заметный бейдж GitHub в правом нижнем углу аватара.
 * Тёмное кольцо отделяет его от фотографии и не даёт бейджу слиться с фоном.
 */
@Composable
fun GitHubBadge(modifier: Modifier = Modifier, size: Dp = 20.dp) {
    Box(
        modifier.size(size).clip(CircleShape)
            .background(Color(0xFF0D1235))
            .padding(2.dp)
            .clip(CircleShape)
            .background(Brush.linearGradient(providerBadgeColors("github")))
            .border(1.dp, Color.White.copy(alpha = 0.45f), CircleShape),
        contentAlignment = Alignment.Center
    ) {
        Text(
            "GH",
            color = Color.White,
            fontWeight = FontWeight.Bold,
            fontSize = (size.value * 0.34f).sp,
            maxLines = 1
        )
    }
}

/**
 * Аватар пользователя: реальная фотография из GitHub/Яндекса (асинхронно,
 * с кэшем) либо аккуратный плейсхолдер. Бейдж GitHub рисуется только для
 * сессий, аутентифицированных через GitHub (см. [showsGithubBadge]).
 */
@Composable
fun Avatar(
    size: Dp,
    user: User? = null,
    modifier: Modifier = Modifier,
    showGithubBadge: Boolean = showsGithubBadge(user)
) {
    val bitmap = rememberAvatarBitmap(user?.picture)
    Box(modifier.size(size)) {
        Box(
            Modifier.matchParentSize().clip(CircleShape)
                .background(Brush.linearGradient(listOf(Accent, Color(0xFF6B3FD4))))
                .border(1.dp, Color.White.copy(alpha = 0.22f), CircleShape),
            contentAlignment = Alignment.Center
        ) {
            if (bitmap != null) {
                Image(
                    bitmap = bitmap,
                    contentDescription = "Аватар",
                    contentScale = ContentScale.Crop,
                    modifier = Modifier.matchParentSize()
                )
            } else {
                Icon(Icons.Rounded.Person, "Аватар", Modifier.size(size * .65f), Color.White)
            }
        }
        if (showGithubBadge) {
            val badge = (size * 0.36f).coerceIn(18.dp, 30.dp)
            GitHubBadge(
                modifier = Modifier.align(Alignment.BottomEnd).offset(x = 2.dp, y = 2.dp),
                size = badge
            )
        }
    }
}

@Composable
fun AccountHeader(user: User?, onAccount: () -> Unit) {
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text("Z", style = TextStyle(
            brush = Brush.linearGradient(listOf(Color(0xFF6FB1FF), Color(0xFF7A4DFF))),
            fontSize = 44.sp, fontWeight = FontWeight.Black, fontStyle = FontStyle.Italic
        ))
        Text("ZanshinDesk", Modifier.padding(start = 14.dp).weight(1f), Color.White, 23.sp)
        // Нажатие на аватар открывает страницу аккаунта.
        Avatar(
            size = 52.dp,
            user = user,
            modifier = Modifier.pressable(onClick = onAccount)
        )
    }
    Row(Modifier.pressable(onClick = onAccount).padding(vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
        Text(
            user?.let { it.email.ifBlank { it.name } } ?: "Вход не выполнен",
            color = Color.White
        )
        Icon(Icons.Rounded.KeyboardArrowDown, "Открыть аккаунт", tint = Color.White)
    }
}

@Composable
fun BottomNavigation(selected: Int, onSelect: (Int) -> Unit, modifier: Modifier) {
    GlassCard(modifier.fillMaxWidth(), 30.dp) {
        BoxWithConstraints(Modifier.padding(8.dp)) {
            val half = maxWidth / 2
            val x by animateDpAsState(half * selected, tween(420, easing = FastOutSlowInEasing), label = "x")
            Box(Modifier.offset(x = x).size(half, 60.dp)
                .background(Brush.radialGradient(listOf(Color(0x884F7DFF), Color.Transparent))))
            Row {
                listOf("Устройства" to Icons.Rounded.Home, "Аккаунт" to Icons.Rounded.Person).forEachIndexed { i, (label, icon) ->
                    val tint by animateColorAsState(if (i == selected) Color(0xFFB0C6FF) else Muted, tween(300), label = "tint")
                    Column(
                        Modifier.width(half).height(60.dp).pressable { onSelect(i) },
                        Arrangement.Center, Alignment.CenterHorizontally
                    ) {
                        Icon(icon, null, tint = tint)
                        Text(label, color = tint, fontSize = 13.sp)
                    }
                }
            }
        }
    }
}

