package com.zanshin.desk

import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.browser.customtabs.CustomTabsIntent
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.scaleIn
import androidx.compose.animation.slideInHorizontally
import androidx.compose.animation.slideOutHorizontally
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.ColumnScope
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.navigationBarsPadding
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.rounded.Add
import androidx.compose.material.icons.rounded.CheckCircle
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.material3.pulltorefresh.PullToRefreshBox
import androidx.compose.material3.pulltorefresh.PullToRefreshDefaults
import androidx.compose.material3.pulltorefresh.rememberPullToRefreshState
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.saveable.rememberSaveable
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.lifecycle.ViewModelProvider
import androidx.lifecycle.compose.LifecycleResumeEffect
import androidx.lifecycle.compose.collectAsStateWithLifecycle
import kotlinx.coroutines.delay

class MainActivity : ComponentActivity() {
    private lateinit var vm: MainViewModel

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        vm = ViewModelProvider(this)[MainViewModel::class.java]
        enableEdgeToEdge(SystemBarStyle.dark(0), SystemBarStyle.dark(0))
        handleAuthIntent(intent)
        setContent { MaterialTheme(darkColorScheme(primary = Accent)) { App(vm) } }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        handleAuthIntent(intent)
    }

    /**
     * Возврат из системного браузера после OAuth приходит по deep link
     * zanshindesk://auth/callback. Здесь проверяется только схема/хост/путь;
     * содержимое параметров проверяет ViewModel и backend (одноразовый ticket + clientNonce).
     */
    private fun handleAuthIntent(intent: Intent?) {
        val data = intent?.data ?: return
        if (intent.action != Intent.ACTION_VIEW) return
        if (data.scheme != MainViewModel.AUTH_REDIRECT_SCHEME ||
            data.host != MainViewModel.AUTH_REDIRECT_HOST ||
            data.path != MainViewModel.AUTH_REDIRECT_PATH
        ) return
        // Гасим data, чтобы повторное создание Activity не обработало тот же ticket.
        intent.data = null
        vm.handleOAuthRedirect(data)
    }
}

/** Открывает OAuth в системном браузере через Custom Tabs; WebView не используется. */
private fun openCustomTab(context: Context, url: String): Boolean {
    val uri = Uri.parse(url)
    return try {
        val customTabs = CustomTabsIntent.Builder()
            .setShowTitle(true)
            .setUrlBarHidingEnabled(true)
            .setShareState(CustomTabsIntent.SHARE_STATE_OFF)
            .build()
        customTabs.intent.data = uri
        context.startActivity(customTabs.intent)
        true
    } catch (e: ActivityNotFoundException) {
        try {
            context.startActivity(Intent(Intent.ACTION_VIEW, uri))
            true
        } catch (second: ActivityNotFoundException) {
            false
        }
    }
}

@OptIn(androidx.compose.material3.ExperimentalMaterial3Api::class)
@Composable
private fun App(vm: MainViewModel) {
    val context = LocalContext.current
    LaunchedEffect(vm) {
        vm.browserRequests.collect { url ->
            if (!openCustomTab(context, url)) vm.onOAuthBrowserLaunchFailed()
        }
    }
    var tab by rememberSaveable { mutableIntStateOf(0) }
    val computers by vm.computers.collectAsStateWithLifecycle()
    val auth by vm.authState.collectAsStateWithLifecycle()
    val refreshing by vm.refreshing.collectAsStateWithLifecycle()
    val session by vm.session.collectAsStateWithLifecycle()
    val controlReady by vm.controlReady.collectAsStateWithLifecycle()
    val viewerSettings by vm.viewerSettings.collectAsStateWithLifecycle()
    val pairing by vm.pairing.collectAsStateWithLifecycle()
    val deleteTarget by vm.deleteTarget.collectAsStateWithLifecycle()
    val authNotice by vm.authNotice.collectAsStateWithLifecycle()
    // 0.7.1: уведомление «Компьютер успешно подключён» показывается после
    // подтверждённой backend привязки и само скрывается через несколько секунд.
    val pairingSuccess = authNotice?.let { it.message == PAIRING_SUCCESS_MESSAGE && !it.isError } == true
    LaunchedEffect(pairingSuccess) {
        if (pairingSuccess) {
            delay(4_500)
            vm.clearAuthNotice()
        }
    }
    // Без входа кнопка «Добавить» ведёт на экран аккаунта, а не в диалог с ошибкой.
    val addComputer: () -> Unit = { if (auth.user == null) tab = 1 else vm.startPairing() }

    Box(Modifier.fillMaxSize()) {
        AnimatedBackground(Modifier.fillMaxSize())
        AnimatedContent(
            session,
            transitionSpec = {
                (fadeIn(tween(350)) + scaleIn(tween(350), .96f)) togetherWith fadeOut(tween(200))
            },
            contentKey = { it != null },
            label = "connection"
        ) { current ->
            if (current != null) {
                ConnectionScreen(
                    session = current,
                    controlReady = controlReady,
                    viewerSettings = viewerSettings,
                    onViewerSettingsChange = vm::updateViewerSettings,
                    onClose = vm::disconnect,
                    onAttachRenderer = vm::attachRenderer,
                    onDetachRenderer = vm::detachRenderer,
                    onSendControl = vm::sendControl
                )
            } else {
                Box(Modifier.fillMaxSize()) {
                    AnimatedContent(
                        tab,
                        Modifier.align(Alignment.TopCenter).safeDrawingPadding().widthIn(max = 560.dp)
                            .fillMaxSize().padding(start = 20.dp, end = 20.dp, top = 16.dp, bottom = 100.dp),
                        transitionSpec = {
                            val dir = if (targetState > initialState) 1 else -1
                            (fadeIn(tween(350)) + slideInHorizontally(tween(420)) { dir * it / 6 }) togetherWith
                                (fadeOut(tween(200)) + slideOutHorizontally(tween(420)) { -dir * it / 6 })
                        },
                        label = "tabs"
                    ) { page ->
                        if (page == 0) {
                            val pull = rememberPullToRefreshState()
                            PullToRefreshBox(
                                isRefreshing = refreshing,
                                onRefresh = vm::refresh,
                                modifier = Modifier.fillMaxSize(),
                                state = pull,
                                indicator = {
                                    PullToRefreshDefaults.Indicator(
                                        state = pull, isRefreshing = refreshing,
                                        modifier = Modifier.align(Alignment.TopCenter),
                                        containerColor = Color(0xFF171C45), color = Accent
                                    )
                                }
                            ) {
                                PageColumn {
                                    AccountHeader(auth.user) { tab = 1 }
                                    Row(
                                        Modifier.fillMaxWidth(),
                                        verticalAlignment = Alignment.CenterVertically
                                    ) {
                                        Text(
                                            "Мои компьютеры",
                                            Modifier.weight(1f),
                                            color = Color.White,
                                            fontSize = 27.sp,
                                            fontWeight = FontWeight.Bold
                                        )
                                        GlassPillButton("Добавить", Icons.Rounded.Add, addComputer)
                                    }
                                    // открытие главного экрана и возврат из фона
                                    LifecycleResumeEffect(Unit) {
                                        vm.refresh()
                                        onPauseOrDispose {}
                                    }
                                    ComputersContent(
                                        state = computers,
                                        signedIn = auth.user != null,
                                        onRetry = vm::refresh,
                                        onConnect = vm::connect,
                                        onAdd = addComputer,
                                        onDelete = vm::requestDelete
                                    )
                                }
                            }
                        } else {
                            PageColumn { AccountScreen(vm) }
                        }
                    }
                    BottomNavigation(
                        tab,
                        { tab = it },
                        Modifier.align(Alignment.BottomCenter).navigationBarsPadding()
                            .widthIn(max = 560.dp).padding(16.dp)
                    )
                }
            }
        }

        PairingDialog(pairing, onDismiss = vm::cancelPairing, onRetry = vm::startPairing)
        DeleteDeviceDialog(deleteTarget, onDismiss = vm::cancelDeleteDialog, onConfirm = vm::confirmDelete)

        // Всплывающее уведомление об успешном подключении компьютера.
        Box(Modifier.fillMaxSize().safeDrawingPadding().padding(top = 14.dp), Alignment.TopCenter) {
            AnimatedVisibility(
                visible = pairingSuccess,
                enter = fadeIn(tween(240)) + scaleIn(tween(280), .92f),
                exit = fadeOut(tween(180))
            ) {
                GlassCard(Modifier.padding(horizontal = 24.dp), 20.dp) {
                    Row(
                        Modifier.padding(horizontal = 18.dp, vertical = 13.dp),
                        verticalAlignment = Alignment.CenterVertically,
                        horizontalArrangement = Arrangement.spacedBy(10.dp)
                    ) {
                        Icon(
                            Icons.Rounded.CheckCircle,
                            contentDescription = null,
                            tint = Online,
                            modifier = Modifier.size(22.dp)
                        )
                        Text(
                            PAIRING_SUCCESS_MESSAGE,
                            color = Color.White,
                            fontSize = 14.sp,
                            fontWeight = FontWeight.SemiBold
                        )
                    }
                }
            }
        }
    }
}

@Composable
private fun PageColumn(content: @Composable ColumnScope.() -> Unit) =
    Column(
        Modifier.fillMaxSize().verticalScroll(rememberScrollState()),
        Arrangement.spacedBy(16.dp),
        content = content
    )
