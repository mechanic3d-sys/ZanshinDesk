package com.zanshin.desk

import androidx.activity.compose.BackHandler
import androidx.compose.animation.core.*
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.*
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.platform.LocalUriHandler
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.*
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

@Composable
fun AccountScreen(vm: MainViewModel) {
    val auth by vm.authState.collectAsStateWithLifecycle()
    val providers by vm.providers.collectAsStateWithLifecycle()
    val identities by vm.identities.collectAsStateWithLifecycle()
    val pending by vm.pendingOAuth.collectAsStateWithLifecycle()
    val exchanging by vm.oauthExchanging.collectAsStateWithLifecycle()
    val starting by vm.oauthStarting.collectAsStateWithLifecycle()
    val notice by vm.authNotice.collectAsStateWithLifecycle()
    val emailFlow by vm.emailFlow.collectAsStateWithLifecycle()
    val unlinkDialog by vm.unlinkDialog.collectAsStateWithLifecycle()
    val user = auth.user

    Box(Modifier.fillMaxWidth(), Alignment.Center) { Avatar(96.dp, user) }
    GlassCard(Modifier.fillMaxWidth()) {
        Column(Modifier.padding(20.dp), Arrangement.spacedBy(6.dp)) {
            Text(
                if (user != null) profileDisplayName(user) ?: "Аккаунт ZanshinDesk" else "Вы не вошли",
                color = Color.White,
                fontSize = 18.sp,
                fontWeight = FontWeight.SemiBold
            )
            if (user != null) {
                githubHandle(user)?.let { handle ->
                    Text(
                        handle,
                        color = Color(0xFFB0C6FF),
                        fontSize = 15.sp,
                        fontWeight = FontWeight.Medium
                    )
                }
                Text(
                    user.email.ifBlank { "Почта не указана" },
                    color = Muted
                )
                // Источник входа берётся из сессии (authProvider), а не из
                // привязанных способов: привязанный GitHub не делает сессию
                // GitHub-сессией и не показывает бейдж на аватаре.
                authSource(user)?.let { source ->
                    Row(
                        Modifier.padding(top = 2.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(8.dp)
                    ) {
                        Text("Вход через", color = Muted, fontSize = 13.sp)
                        ProviderBadge(source, 20.dp)
                        Text(
                            providerTitle(source),
                            color = Color.White,
                            fontSize = 13.sp,
                            fontWeight = FontWeight.SemiBold
                        )
                    }
                }
            } else {
                Text(
                    "Один аккаунт для всех ваших компьютеров",
                    color = Muted
                )
            }
        }
    }

    if (user == null) {
        SignedOutAuthSection(
            auth = auth,
            providers = providers,
            pending = pending,
            exchanging = exchanging,
            starting = starting,
            notice = notice,
            emailFlowOpen = emailFlow != EmailFlowState.Hidden,
            onStartOAuth = vm::startOAuth,
            onOpenEmail = { vm.openEmailFlow(AuthMode.Login) },
            onGoogle = vm::signIn,
            onOpenBrowserAgain = vm::openPendingOAuthInBrowser,
            onRetryExchange = vm::retryOAuthExchange,
            onCancelPending = vm::cancelPendingOAuth
        )
    } else {
        SignedInAuthSection(
            providers = providers,
            identities = identities,
            pending = pending,
            exchanging = exchanging,
            starting = starting,
            notice = notice,
            unlinkDialogOpen = unlinkDialog != null,
            emailFlowOpen = emailFlow != EmailFlowState.Hidden,
            onStartOAuth = vm::startOAuth,
            onOpenEmail = { vm.openEmailFlow(AuthMode.Link) },
            onOpenBrowserAgain = vm::openPendingOAuthInBrowser,
            onRetryExchange = vm::retryOAuthExchange,
            onCancelPending = vm::cancelPendingOAuth,
            onRefreshIdentities = vm::refreshIdentities,
            onRequestUnlink = vm::requestUnlink,
            onSignOut = vm::signOut
        )
    }

    EmailAuthDialog(
        state = emailFlow,
        onEmailChange = vm::updateEmailInput,
        onCodeChange = vm::updateEmailCode,
        onRequest = vm::submitEmailRequest,
        onVerify = vm::submitEmailVerify,
        onResend = vm::resendEmailCode,
        onBackToEmail = vm::backToEmailStep,
        onDismiss = vm::cancelEmailFlow
    )
    UnlinkConfirmDialog(
        state = unlinkDialog,
        onDismiss = vm::cancelUnlinkDialog,
        onConfirm = vm::confirmUnlink
    )

    Text("ZanshinDesk ${BuildConfig.VERSION_NAME}", color = Muted, fontSize = 13.sp)
}

@Composable
private fun SignedOutAuthSection(
    auth: AuthState,
    providers: ProvidersState,
    pending: PendingOAuth?,
    exchanging: Boolean,
    starting: String?,
    notice: AuthNotice?,
    emailFlowOpen: Boolean,
    onStartOAuth: (String, AuthMode) -> Unit,
    onOpenEmail: () -> Unit,
    onGoogle: () -> Unit,
    onOpenBrowserAgain: () -> Unit,
    onRetryExchange: () -> Unit,
    onCancelPending: () -> Unit
) {
    val googleLoading = auth == AuthState.Loading
    val enabled = starting == null && !googleLoading && !emailFlowOpen && pending == null

    if (googleLoading) {
        Column(
            Modifier.fillMaxWidth().padding(vertical = 8.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            CircularProgressIndicator(color = Accent)
            Text("Выполняется вход…", color = Muted, fontSize = 13.sp)
        }
    }
    if (pending != null) {
        PendingOAuthCard(
            pending = pending,
            exchanging = exchanging,
            onOpenAgain = onOpenBrowserAgain,
            onRetry = onRetryExchange,
            onCancel = onCancelPending
        )
        NoticeBanner(notice)
    } else {
        Text(
            "Выберите способ входа",
            Modifier.padding(top = 4.dp),
            color = Color.White,
            fontSize = 18.sp,
            fontWeight = FontWeight.SemiBold
        )
        Text(
            "Яндекс ID, GitHub или почта — у всех способов один аккаунт ZanshinDesk и одни и те же компьютеры.",
            color = Muted,
            fontSize = 13.sp,
            lineHeight = 18.sp
        )
        NoticeBanner(notice)
        if (auth is AuthState.Error && !googleLoading) {
            Text(auth.message, color = Color(0xFFFFA6B4), fontSize = 14.sp, lineHeight = 19.sp)
        }
        GlassActionButton(
            text = "Продолжить с Яндексом",
            provider = "yandex",
            onClick = { onStartOAuth("yandex", AuthMode.Login) },
            enabled = enabled,
            loading = starting == "yandex",
            subtitle = providerWarning(providers, "yandex")
        )
        GlassActionButton(
            text = "Продолжить с GitHub",
            provider = "github",
            onClick = { onStartOAuth("github", AuthMode.Login) },
            enabled = enabled,
            loading = starting == "github",
            subtitle = providerWarning(providers, "github")
        )
        GlassActionButton(
            text = "Войти по электронной почте",
            provider = "email",
            onClick = onOpenEmail,
            enabled = enabled,
            subtitle = providerWarning(providers, "email")
        )
        if (BuildConfig.GOOGLE_WEB_CLIENT_ID.isNotBlank()) {
            Text(
                "Или",
                Modifier.fillMaxWidth().padding(top = 2.dp),
                color = Muted,
                fontSize = 12.sp,
                textAlign = TextAlign.Center
            )
            GlassActionButton(
                text = "Продолжить с Google",
                provider = "google",
                onClick = onGoogle,
                enabled = enabled,
                loading = googleLoading,
                subtitle = providerWarning(providers, "google")
            )
        }
        if (providers is ProvidersState.Error) {
            Text(
                "Не удалось проверить настройки способов входа: ${providers.message}",
                color = Muted,
                fontSize = 12.sp
            )
        }
        GlassCard(Modifier.fillMaxWidth(), 18.dp) {
            Text(
                "Вход через Яндекс и GitHub открывается в системном браузере. Приложение не использует встроенный WebView и не видит ваш пароль от почты или соцсети.",
                Modifier.padding(16.dp),
                color = Muted,
                fontSize = 12.sp,
                lineHeight = 17.sp
            )
        }
    }
}

@Composable
private fun SignedInAuthSection(
    providers: ProvidersState,
    identities: IdentitiesState,
    pending: PendingOAuth?,
    exchanging: Boolean,
    starting: String?,
    notice: AuthNotice?,
    unlinkDialogOpen: Boolean,
    emailFlowOpen: Boolean,
    onStartOAuth: (String, AuthMode) -> Unit,
    onOpenEmail: () -> Unit,
    onOpenBrowserAgain: () -> Unit,
    onRetryExchange: () -> Unit,
    onCancelPending: () -> Unit,
    onRefreshIdentities: () -> Unit,
    onRequestUnlink: (String) -> Unit,
    onSignOut: () -> Unit
) {
    val uri = LocalUriHandler.current
    Text(
        "Способы входа",
        Modifier.padding(top = 4.dp),
        color = Color.White,
        fontSize = 18.sp,
        fontWeight = FontWeight.SemiBold
    )
    Text(
        "Все способы ведут в один аккаунт ZanshinDesk и открывают доступ к одним и тем же компьютерам.",
        color = Muted,
        fontSize = 13.sp,
        lineHeight = 18.sp
    )
    NoticeBanner(notice)

    when (identities) {
        IdentitiesState.Loading -> {
            GlassCard(Modifier.fillMaxWidth(), 18.dp) {
                Column(
                    Modifier.fillMaxWidth().padding(20.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                    verticalArrangement = Arrangement.spacedBy(10.dp)
                ) {
                    CircularProgressIndicator(color = Accent)
                    Text("Загружаем способы входа…", color = Muted, fontSize = 13.sp)
                }
            }
        }

        is IdentitiesState.Error -> {
            GlassCard(Modifier.fillMaxWidth(), 18.dp) {
                Column(
                    Modifier.fillMaxWidth().padding(18.dp),
                    verticalArrangement = Arrangement.spacedBy(8.dp)
                ) {
                    Text("Не удалось загрузить способы входа", color = Color.White, fontWeight = FontWeight.SemiBold)
                    Text(identities.message, color = Muted, fontSize = 13.sp)
                    GlassButton("Повторить", onRefreshIdentities)
                }
            }
        }

        is IdentitiesState.Loaded -> {
            val list = identities.identities
            val linked = list.map { it.provider }.toSet()
            val loadedProviders = (providers as? ProvidersState.Loaded)?.providers

            Column(verticalArrangement = Arrangement.spacedBy(12.dp)) {
                list.forEach { identity ->
                    IdentityCard(
                        identity = identity,
                        canUnlink = list.size > 1 && !unlinkDialogOpen,
                        onUnlink = { onRequestUnlink(identity.provider) }
                    )
                }
            }
            if (list.size <= 1) {
                Text(
                    "Нельзя отвязать единственный способ входа: иначе вы потеряете доступ к аккаунту.",
                    color = Muted,
                    fontSize = 12.sp,
                    lineHeight = 16.sp
                )
            }

            if (pending != null) {
                PendingOAuthCard(
                    pending = pending,
                    exchanging = exchanging,
                    onOpenAgain = onOpenBrowserAgain,
                    onRetry = onRetryExchange,
                    onCancel = onCancelPending
                )
            } else {
                val canStartLink = starting == null && !emailFlowOpen && !unlinkDialogOpen
                val unlinked = listOf("yandex", "github", "email").filter { provider ->
                    provider !in linked && providerAllowed(loadedProviders, provider)
                }
                if (unlinked.isNotEmpty()) {
                    Text(
                        "Добавить способ входа",
                        Modifier.padding(top = 4.dp),
                        color = Color.White,
                        fontSize = 17.sp,
                        fontWeight = FontWeight.SemiBold
                    )
                    Text(
                        "Привязка подтвердит владение вторым аккаунтом. Мы не объединяем аккаунты только по совпадению email.",
                        color = Muted,
                        fontSize = 13.sp,
                        lineHeight = 18.sp
                    )
                    unlinked.forEach { provider ->
                        when (provider) {
                            "yandex" -> GlassActionButton(
                                text = "Привязать Яндекс",
                                provider = "yandex",
                                onClick = { onStartOAuth("yandex", AuthMode.Link) },
                                enabled = canStartLink,
                                loading = starting == "yandex",
                                subtitle = "Подтвердить вход через Яндекс ID"
                            )
                            "github" -> GlassActionButton(
                                text = "Привязать GitHub",
                                provider = "github",
                                onClick = { onStartOAuth("github", AuthMode.Link) },
                                enabled = canStartLink,
                                loading = starting == "github",
                                subtitle = "Подтвердить вход через GitHub"
                            )
                            "email" -> GlassActionButton(
                                text = "Привязать почту",
                                provider = "email",
                                onClick = onOpenEmail,
                                enabled = canStartLink,
                                subtitle = "Подтвердить адрес кодом из письма"
                            )
                        }
                    }
                } else if (loadedProviders != null && linked.size < 4 &&
                    listOf("yandex", "github", "email", "google").any { it !in linked && !providerFlag(loadedProviders, it) }
                ) {
                    Text(
                        "Часть способов входа не настроена на сервере, поэтому привязать их сейчас нельзя.",
                        color = Muted,
                        fontSize = 12.sp,
                        lineHeight = 16.sp
                    )
                }
            }

            if ("google" in linked) {
                GlassButton("Управление аккаунтом Google", onClick = { uri.openUri("https://myaccount.google.com") })
            }
        }
    }

    GlassButton("Выйти", onSignOut)
}

@Composable
private fun PendingOAuthCard(
    pending: PendingOAuth,
    exchanging: Boolean,
    onOpenAgain: () -> Unit,
    onRetry: () -> Unit,
    onCancel: () -> Unit
) {
    GlassCard(Modifier.fillMaxWidth()) {
        Column(
            Modifier.fillMaxWidth().padding(20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
            verticalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            ProviderBadge(pending.provider, 54.dp)
            Text(
                when {
                    pending.mode == AuthMode.Link && pending.ticket != null -> "Завершаем привязку ${providerTitle(pending.provider)}"
                    pending.mode == AuthMode.Link -> "Привязываем ${providerTitle(pending.provider)}"
                    pending.ticket != null -> "Завершаем вход через ${providerTitle(pending.provider)}"
                    else -> "Вход через ${providerTitle(pending.provider)}"
                },
                color = Color.White,
                fontSize = 18.sp,
                fontWeight = FontWeight.SemiBold,
                textAlign = TextAlign.Center
            )
            if (pending.ticket != null) {
                if (exchanging) {
                    CircularProgressIndicator(color = Accent)
                    Text("Обмениваем одноразовое подтверждение на сессию…", color = Muted, textAlign = TextAlign.Center)
                } else {
                    Text(
                        "Не удалось завершить вход. Проверьте подключение к интернету и нажмите «Повторить».",
                        color = Muted,
                        textAlign = TextAlign.Center
                    )
                }
                GlassButton(
                    if (exchanging) "Завершаем…" else "Повторить",
                    onRetry,
                    enabled = !exchanging,
                    loading = exchanging
                )
            } else {
                CircularProgressIndicator(color = Accent)
                Text(
                    if (pending.mode == AuthMode.Link) {
                        "Подтвердите вход в открывшемся браузере, чтобы привязать ${providerTitle(pending.provider)}. После возврата в приложение привязка завершится автоматически."
                    } else {
                        "Подтвердите вход в открывшемся браузере. После возврата в приложение вход завершится автоматически."
                    },
                    color = Muted,
                    textAlign = TextAlign.Center
                )
                GlassButton("Открыть браузер снова", onOpenAgain, enabled = !exchanging)
            }
            GlassButton("Отменить", onCancel, enabled = !exchanging)
        }
    }
}

@Composable
private fun NoticeBanner(notice: AuthNotice?) {
    if (notice == null) return
    val color = if (notice.isError) Color(0xFFFFA6B4) else Color(0xFF9DE3FF)
    GlassCard(Modifier.fillMaxWidth(), 16.dp) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.Top,
            horizontalArrangement = Arrangement.spacedBy(10.dp)
        ) {
            Box(
                Modifier.padding(top = 5.dp).size(8.dp).clip(CircleShape).background(color)
            )
            Text(notice.message, color = color, fontSize = 13.sp, lineHeight = 18.sp)
        }
    }
}

@Composable
private fun IdentityCard(
    identity: AuthIdentity,
    canUnlink: Boolean,
    onUnlink: () -> Unit
) {
    GlassCard(Modifier.fillMaxWidth(), 18.dp) {
        Row(
            Modifier.fillMaxWidth().padding(horizontal = 14.dp, vertical = 12.dp),
            verticalAlignment = Alignment.CenterVertically,
            horizontalArrangement = Arrangement.spacedBy(12.dp)
        ) {
            ProviderBadge(identity.provider, 40.dp)
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                Row(verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.spacedBy(6.dp)) {
                    Text(providerTitle(identity.provider), color = Color.White, fontWeight = FontWeight.SemiBold, fontSize = 15.sp)
                    if (identity.emailVerified) {
                        Icon(Icons.Rounded.CheckCircle, "Email подтверждён", Modifier.size(15.dp), tint = Online)
                    }
                }
                Text(
                    when {
                        !identity.email.isNullOrBlank() -> identity.email
                        identity.provider == "github" -> "Email не указан или не подтверждён"
                        else -> "Email не указан"
                    },
                    color = Muted,
                    fontSize = 13.sp
                )
                val summary = buildString {
                    append(if (identity.emailVerified) "Подтверждён" else "Email не подтверждён")
                    if (identity.createdAt > 0) append(" · с ").append(formatIdentityDate(identity.createdAt))
                }
                Text(summary, color = Muted, fontSize = 11.sp)
            }
            Box(
                Modifier.clip(RoundedCornerShape(12.dp))
                    .pressable(enabled = canUnlink, onClick = onUnlink)
                    .padding(horizontal = 10.dp, vertical = 8.dp)
            ) {
                Text(
                    "Отвязать",
                    color = if (canUnlink) Color(0xFFFFB3BE) else Muted.copy(alpha = 0.4f),
                    fontSize = 13.sp,
                    fontWeight = FontWeight.SemiBold
                )
            }
        }
    }
}

private fun formatIdentityDate(timestampMs: Long): String = runCatching {
    SimpleDateFormat("dd.MM.yyyy", Locale.getDefault()).format(Date(timestampMs))
}.getOrDefault("")

private fun providerFlag(providers: AuthProviders, provider: String): Boolean = when (provider) {
    "yandex" -> providers.yandex
    "github" -> providers.github
    "email" -> providers.email
    "google" -> providers.google
    else -> false
}

private fun providerAllowed(providers: AuthProviders?, provider: String): Boolean =
    providers == null || providerFlag(providers, provider)

private fun providerWarning(state: ProvidersState, provider: String): String? {
    val loaded = state as? ProvidersState.Loaded ?: return null
    if (providerFlag(loaded.providers, provider)) return null
    return when (provider) {
        "yandex", "github", "google" -> "Не настроен на сервере"
        "email" -> "Отправка писем не настроена на сервере"
        else -> null
    }
}

@Composable
fun ConnectionScreen(session: Session, onClose: () -> Unit) {
    BackHandler(onBack = onClose)
    val state = session.state
    Column(
        Modifier.fillMaxSize().safeDrawingPadding().padding(24.dp),
        Arrangement.spacedBy(20.dp, Alignment.CenterVertically), Alignment.CenterHorizontally
    ) {
        val wave by rememberInfiniteTransition(label = "rings").animateFloat(
            0f, 1f, infiniteRepeatable(tween(2400, easing = LinearEasing)), label = "wave"
        )
        Canvas(Modifier.size(200.dp)) {
            val r = size.minDimension / 2
            val color = if (state is ConnectionState.Failed) Muted else Accent
            if (state is ConnectionState.Connecting) repeat(3) {
                val p = (wave + it / 3f) % 1f
                drawCircle(color.copy(alpha = 1f - p), r * (.3f + .7f * p), style = Stroke(2.dp.toPx()))
            }
            drawCircle(color.copy(alpha = .35f), r * .3f)
        }
        Text(session.computer.name, color = Color.White, fontSize = 27.sp, fontWeight = FontWeight.Bold)
        Text(
            when (state) {
                ConnectionState.Connecting -> "Подключение…"
                is ConnectionState.Connected -> "Подключено"
                is ConnectionState.Failed -> state.reason
            }, color = Muted, textAlign = TextAlign.Center
        )
        GlassCard(Modifier.fillMaxWidth()) {
            val quality = (state as? ConnectionState.Connected)?.let { "${it.pingMs} мс, ${it.fps} FPS" } ?: "нет данных"
            Text("Качество соединения: $quality", Modifier.padding(20.dp), Color.White)
        }
        GlassButton(
            when (state) {
                ConnectionState.Connecting -> "Отменить"
                is ConnectionState.Connected -> "Отключиться"
                is ConnectionState.Failed -> "Назад к устройствам"
            }, onClose
        )
    }
}
