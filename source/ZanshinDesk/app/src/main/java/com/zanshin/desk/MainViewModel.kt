package com.zanshin.desk

import android.app.Application
import android.net.Uri
import androidx.lifecycle.AndroidViewModel
import androidx.lifecycle.viewModelScope
import java.io.IOException
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.SharedFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.collectLatest
import kotlinx.coroutines.flow.distinctUntilChanged
import kotlinx.coroutines.flow.map
import kotlinx.coroutines.launch

data class Session(val computer: Computer, val state: ConnectionState)

sealed interface PairingUiState {
    data object Hidden : PairingUiState
    data object Loading : PairingUiState
    data class Ready(val pairingCode: PairingCode) : PairingUiState
    data class Error(val message: String) : PairingUiState
}

data class DeleteDialogState(
    val computer: Computer,
    val deleting: Boolean = false,
    val error: String? = null
)

class MainViewModel(application: Application) : AndroidViewModel(application) {
    private val transport = HttpTransport(BuildConfig.BACKEND_BASE_URL)
    private val authRemote = AuthRemote(transport)
    private val auth: AuthRepository = BackendAuthRepository(
        remote = authRemote,
        store = EncryptedSessionStore(application),
        google = CredentialManagerGoogleIdTokenProvider(application, BuildConfig.GOOGLE_WEB_CLIENT_ID)
    )
    private val backend = BackendApi(transport, auth)
    private val _controlReady = MutableStateFlow(false)
    /** DataChannel `control` открыт: можно отправлять мышь/клавиатуру на Host. */
    val controlReady: StateFlow<Boolean> = _controlReady.asStateFlow()
    private val remote = WebRtcRemoteConnection(application, transport, auth) { open ->
        _controlReady.value = open
    }

    private val viewerSettingsStore = ViewerSettingsStore(application)
    private val _viewerSettings = MutableStateFlow(viewerSettingsStore.load())
    /** Viewer stream settings, orientation, touch mode and stats overlay state. */
    val viewerSettings: StateFlow<ViewerSettings> = _viewerSettings.asStateFlow()

    private val repository = ComputerRepository(HttpDeviceApi(backend))
    val computers: StateFlow<ComputersState> = repository.state
    val authState: StateFlow<AuthState> = auth.state

    private val _refreshing = MutableStateFlow(false)
    val refreshing: StateFlow<Boolean> = _refreshing.asStateFlow()

    private val _session = MutableStateFlow<Session?>(null)
    val session: StateFlow<Session?> = _session.asStateFlow()

    private val _pairing = MutableStateFlow<PairingUiState>(PairingUiState.Hidden)
    val pairing: StateFlow<PairingUiState> = _pairing.asStateFlow()

    private val _deleteTarget = MutableStateFlow<DeleteDialogState?>(null)
    val deleteTarget: StateFlow<DeleteDialogState?> = _deleteTarget.asStateFlow()

    // --- 0.6.0: способы входа, OAuth через браузер, email-коды и связанные методы ---

    private val _providers = MutableStateFlow<ProvidersState>(ProvidersState.Loading)
    val providers: StateFlow<ProvidersState> = _providers.asStateFlow()

    private val _identities = MutableStateFlow<IdentitiesState>(IdentitiesState.Loading)
    val identities: StateFlow<IdentitiesState> = _identities.asStateFlow()

    private val _authNotice = MutableStateFlow<AuthNotice?>(null)
    val authNotice: StateFlow<AuthNotice?> = _authNotice.asStateFlow()

    private val _oauthStarting = MutableStateFlow<String?>(null)
    val oauthStarting: StateFlow<String?> = _oauthStarting.asStateFlow()

    private val _pendingOAuth = MutableStateFlow<PendingOAuth?>(null)
    val pendingOAuth: StateFlow<PendingOAuth?> = _pendingOAuth.asStateFlow()

    private val _oauthExchanging = MutableStateFlow(false)
    val oauthExchanging: StateFlow<Boolean> = _oauthExchanging.asStateFlow()

    private val _emailFlow = MutableStateFlow<EmailFlowState>(EmailFlowState.Hidden)
    val emailFlow: StateFlow<EmailFlowState> = _emailFlow.asStateFlow()

    private val _unlinkDialog = MutableStateFlow<UnlinkDialogState?>(null)
    val unlinkDialog: StateFlow<UnlinkDialogState?> = _unlinkDialog.asStateFlow()

    /** URL для открытия в системном браузере (Custom Tabs); обрабатывает UI-слой. */
    private val _browserRequests = MutableSharedFlow<String>(extraBufferCapacity = 1)
    val browserRequests: SharedFlow<String> = _browserRequests.asSharedFlow()

    private var connectionJob: Job? = null
    private var refreshJob: Job? = null
    private var refreshSequence = 0L
    private var pairingJob: Job? = null
    private var deleteJob: Job? = null
    private var oauthJob: Job? = null
    private var oauthExpiryJob: Job? = null
    private var identitiesJob: Job? = null
    private var emailJob: Job? = null
    private var unlinkJob: Job? = null
    private var lastHandledRedirect: String? = null

    init {
        // Keep the remote aware of saved preferences even before the first
        // connection; it will send them when the DataChannel opens.
        remote.setStreamSettings(streamSettingsJson(_viewerSettings.value.stream))
        loadProviders()
        viewModelScope.launch {
            auth.state.map { it.user?.id }.distinctUntilChanged().collectLatest { id ->
                // Смена аккаунта: закрываем чужие диалоги, соединение и список.
                disconnect()
                cancelPairing()
                cancelDeleteDialog()
                // Не ждём блокирующий HTTP-вызов старого refresh: generation в
                // репозитории не даст его результату попасть в новый аккаунт.
                refreshJob?.cancel()
                refreshJob = null
                refreshSequence++
                _refreshing.value = false
                repository.reset(id)
                onAccountChanged(id)
                if (id != null) {
                    refresh()
                    // WebSocket-поток живёт до смены пользователя; generation в
                    // репозитории отбрасывает любые запоздавшие ответы.
                    repository.observeUpdates()
                } else {
                    repository.refresh()
                }
            }
        }
    }

    private fun onAccountChanged(id: String?) {
        // Любой незавершённый OAuth-поток принадлежал прежнему состоянию входа.
        oauthExpiryJob?.cancel()
        oauthExpiryJob = null
        _pendingOAuth.value = null
        _oauthStarting.value = null
        _oauthExchanging.value = false
        _unlinkDialog.value = null
        unlinkJob?.cancel()
        unlinkJob = null
        if (id == null) {
            oauthJob?.cancel()
            oauthJob = null
            emailJob?.cancel()
            emailJob = null
            _emailFlow.value = EmailFlowState.Hidden
            _identities.value = IdentitiesState.Loading
        } else {
            _authNotice.value = null
            loadIdentities(showLoading = true)
        }
    }

    private fun loadProviders() {
        viewModelScope.launch {
            _providers.value = ProvidersState.Loading
            try {
                _providers.value = ProvidersState.Loaded(authRemote.providers())
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                _providers.value = ProvidersState.Error(authFlowError(e))
            }
        }
    }

    private fun loadIdentities(showLoading: Boolean) {
        val userId = auth.state.value.user?.id ?: return
        identitiesJob?.cancel()
        if (showLoading) _identities.value = IdentitiesState.Loading
        identitiesJob = viewModelScope.launch {
            try {
                val list = backend.identities()
                if (auth.state.value.user?.id == userId) {
                    _identities.value = IdentitiesState.Loaded(list)
                }
            } catch (e: CancellationException) {
                throw e
            } catch (e: Exception) {
                if (auth.state.value.user?.id == userId) {
                    _identities.value = IdentitiesState.Error(authFlowError(e))
                }
            }
        }
    }

    fun refreshIdentities() {
        if (auth.state.value.user == null) return
        loadIdentities(showLoading = _identities.value !is IdentitiesState.Loaded)
    }

    private fun authFlowError(error: Throwable): String = when (error) {
        is IOException -> friendlyNetworkMessage(error)
        else -> "Не удалось выполнить запрос. Проверьте подключение и попробуйте ещё раз."
    }

    // ------------------------------------------------------------------
    // OAuth: Яндекс ID и GitHub через системный браузер (Custom Tabs)
    // ------------------------------------------------------------------

    private fun authBusy(): Boolean =
        auth.state.value == AuthState.Loading ||
            _oauthStarting.value != null ||
            _pendingOAuth.value != null ||
            _oauthExchanging.value ||
            _emailFlow.value != EmailFlowState.Hidden ||
            _unlinkDialog.value != null

    fun startOAuth(provider: String, mode: AuthMode) {
        if (authBusy()) return
        if (auth.state.value.user == null && mode == AuthMode.Link) return
        auth.clearError()
        _authNotice.value = null
        _oauthStarting.value = provider
        oauthJob?.cancel()
        oauthJob = viewModelScope.launch {
            try {
                val clientNonce = generateClientNonce()
                val response = when (mode) {
                    AuthMode.Login -> authRemote.oauthStart(provider, mode.wire, clientNonce)
                    AuthMode.Link -> backend.oauthLinkStart(provider, clientNonce)
                }
                val pending = PendingOAuth(
                    flowId = newFlowId(),
                    provider = provider,
                    mode = mode,
                    clientNonce = clientNonce,
                    authorizationUrl = response.authorizationUrl,
                    expiresAt = response.expiresAt
                )
                _pendingOAuth.value = pending
                _oauthStarting.value = null
                scheduleOAuthExpiry(pending)
                _browserRequests.emit(response.authorizationUrl)
            } catch (e: CancellationException) {
                _oauthStarting.value = null
                throw e
            } catch (e: Exception) {
                _oauthStarting.value = null
                val action = if (mode == AuthMode.Link) "начать привязку" else "начать вход"
                _authNotice.value = AuthNotice(
                    "Не удалось $action через ${providerTitle(provider)}: ${authFlowError(e)}",
                    isError = true
                )
                if (mode == AuthMode.Link && e is ApiException && e.code == "provider_already_linked") {
                    refreshIdentities()
                }
            }
        }
    }

    private fun scheduleOAuthExpiry(pending: PendingOAuth) {
        oauthExpiryJob?.cancel()
        oauthExpiryJob = viewModelScope.launch {
            val waitMs = pending.expiresAt - System.currentTimeMillis()
            if (waitMs > 0) delay(waitMs)
            if (_pendingOAuth.value?.flowId == pending.flowId && !_oauthExchanging.value) {
                _pendingOAuth.value = null
                _authNotice.value = AuthNotice("Время на вход истекло. Начните заново.", isError = true)
            }
        }
    }

    fun openPendingOAuthInBrowser() {
        val pending = _pendingOAuth.value ?: return
        if (pending.ticket != null || _oauthExchanging.value) return
        if (System.currentTimeMillis() >= pending.expiresAt) {
            clearPendingOAuth()
            _authNotice.value = AuthNotice("Время на вход истекло. Начните заново.", isError = true)
            return
        }
        _browserRequests.tryEmit(pending.authorizationUrl)
    }

    /** Вызывается UI, если Custom Tabs не удалось открыть (на устройстве нет браузера). */
    fun onOAuthBrowserLaunchFailed() {
        if (_pendingOAuth.value == null) return
        clearPendingOAuth()
        _authNotice.value = AuthNotice(
            "Не удалось открыть системный браузер. Установите браузер и попробуйте снова.",
            isError = true
        )
    }

    fun cancelPendingOAuth() {
        val pending = _pendingOAuth.value ?: return
        if (_oauthExchanging.value) return
        clearPendingOAuth()
        _authNotice.value = AuthNotice(
            if (pending.mode == AuthMode.Link) "Привязка ${providerTitle(pending.provider)} отменена."
            else "Вход через ${providerTitle(pending.provider)} отменён.",
            isError = false
        )
    }

    private fun clearPendingOAuth() {
        oauthExpiryJob?.cancel()
        oauthExpiryJob = null
        _pendingOAuth.value = null
        _oauthExchanging.value = false
    }

    /**
     * Обрабатывает возврат из системного браузера по deep link
     * `zanshindesk://auth/callback`. ticket одноразовый и обменивается только
     * вместе с clientNonce исходного потока; данные пользователя из URL не доверяются.
     */
    fun handleOAuthRedirect(uri: Uri) {
        if (uri.scheme != AUTH_REDIRECT_SCHEME || uri.host != AUTH_REDIRECT_HOST || uri.path != AUTH_REDIRECT_PATH) {
            return
        }
        val raw = uri.toString()
        if (raw == lastHandledRedirect) return
        lastHandledRedirect = raw

        val pending = _pendingOAuth.value
        if (pending == null) {
            _authNotice.value = AuthNotice("Ссылка входа устарела. Начните вход заново.", isError = true)
            return
        }
        if (_oauthExchanging.value) return

        val providerError = uri.getQueryParameter("error")
        if (!providerError.isNullOrBlank()) {
            clearPendingOAuth()
            _authNotice.value = when (providerError) {
                "access_denied" -> AuthNotice(
                    if (pending.mode == AuthMode.Link) "Привязка ${providerTitle(pending.provider)} отменена."
                    else "Вход через ${providerTitle(pending.provider)} отменён.",
                    isError = false
                )
                else -> AuthNotice("Провайдер не подтвердил вход. Попробуйте ещё раз.", isError = true)
            }
            return
        }

        val ticket = uri.getQueryParameter("ticket")?.trim().orEmpty()
        if (ticket.isEmpty()) {
            clearPendingOAuth()
            _authNotice.value = AuthNotice(
                "Не удалось завершить вход: сервер не вернул подтверждение. Попробуйте ещё раз.",
                isError = true
            )
            return
        }
        if (uri.getQueryParameter("mode") != pending.mode.wire) {
            clearPendingOAuth()
            _authNotice.value = AuthNotice("Сессия входа устарела. Начните заново.", isError = true)
            return
        }
        if (System.currentTimeMillis() >= pending.expiresAt) {
            clearPendingOAuth()
            _authNotice.value = AuthNotice("Время на вход истекло. Начните заново.", isError = true)
            return
        }

        val withTicket = pending.copy(ticket = ticket)
        _pendingOAuth.value = withTicket
        exchangeOAuthTicket(withTicket, ticket)
    }

    fun retryOAuthExchange() {
        val pending = _pendingOAuth.value ?: return
        val ticket = pending.ticket ?: return
        if (_oauthExchanging.value) return
        exchangeOAuthTicket(pending, ticket)
    }

    private fun exchangeOAuthTicket(pending: PendingOAuth, ticket: String) {
        _oauthExchanging.value = true
        _authNotice.value = null
        oauthJob?.cancel()
        oauthJob = viewModelScope.launch {
            try {
                when (pending.mode) {
                    AuthMode.Login -> {
                        val response = authRemote.oauthExchange(ticket, pending.clientNonce)
                        if (_pendingOAuth.value?.flowId != pending.flowId) return@launch
                        auth.adoptSession(response)
                        clearPendingOAuth()
                        _authNotice.value = null
                    }
                    AuthMode.Link -> {
                        val list = backend.oauthLinkExchange(ticket, pending.clientNonce)
                        if (_pendingOAuth.value?.flowId != pending.flowId) return@launch
                        _identities.value = IdentitiesState.Loaded(list)
                        _authNotice.value = AuthNotice(
                            "Способ входа «${providerTitle(pending.provider)}» привязан к аккаунту.",
                            isError = false
                        )
                        clearPendingOAuth()
                    }
                }
            } catch (e: CancellationException) {
                if (_pendingOAuth.value?.flowId == pending.flowId) {
                    _oauthExchanging.value = false
                }
                throw e
            } catch (e: ApiException) {
                if (_pendingOAuth.value?.flowId == pending.flowId) {
                    clearPendingOAuth()
                    _authNotice.value = AuthNotice(
                        when (e.code) {
                            "invalid_exchange_ticket" ->
                                "Ссылка входа устарела или уже использована. Начните заново."
                            else -> e.message
                        },
                        isError = true
                    )
                }
            } catch (e: SessionExpiredException) {
                if (_pendingOAuth.value?.flowId == pending.flowId) {
                    clearPendingOAuth()
                    _authNotice.value = AuthNotice("Сессия истекла. Войдите снова.", isError = true)
                }
            } catch (e: IOException) {
                if (_pendingOAuth.value?.flowId == pending.flowId) {
                    // Сеть пропала после возврата из браузера: ticket остаётся
                    // одноразовым, поэтому даём повторить обмен вручную.
                    _oauthExchanging.value = false
                    _pendingOAuth.value = pending.copy(ticket = ticket)
                    _authNotice.value = AuthNotice(
                        "Не удалось завершить вход: ${friendlyNetworkMessage(e)} Нажмите «Повторить».",
                        isError = true
                    )
                }
            } catch (e: Exception) {
                if (_pendingOAuth.value?.flowId == pending.flowId) {
                    clearPendingOAuth()
                    _authNotice.value = AuthNotice(
                        "Не удалось завершить вход. Попробуйте ещё раз.",
                        isError = true
                    )
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Email OTP: два шага (адрес -> код), cooldown и повторная отправка
    // ------------------------------------------------------------------

    fun openEmailFlow(mode: AuthMode) {
        if (authBusy()) return
        if (mode == AuthMode.Link && auth.state.value.user == null) return
        auth.clearError()
        _authNotice.value = null
        _emailFlow.value = EmailFlowState.EnterEmail(mode = mode)
    }

    fun updateEmailInput(value: String) {
        val current = _emailFlow.value as? EmailFlowState.EnterEmail ?: return
        if (current.sending) return
        _emailFlow.value = current.copy(email = value.take(254), error = null)
    }

    fun updateEmailCode(value: String) {
        val current = _emailFlow.value as? EmailFlowState.EnterCode ?: return
        if (current.verifying || current.resending) return
        val digits = value.filter { it in '0'..'9' }.take(6)
        _emailFlow.value = current.copy(code = digits, error = null, notice = null)
    }

    private suspend fun requestEmailCode(email: String, mode: AuthMode): EmailRequestResponse = when (mode) {
        AuthMode.Login -> authRemote.emailRequest(email, mode.wire)
        AuthMode.Link -> backend.requestEmailLinkCode(email)
    }

    fun submitEmailRequest() {
        val current = _emailFlow.value as? EmailFlowState.EnterEmail ?: return
        if (current.sending) return
        val email = current.email.trim()
        if (email.isEmpty()) {
            _emailFlow.value = current.copy(error = "Введите адрес электронной почты.")
            return
        }
        _emailFlow.value = current.copy(email = email, sending = true, error = null)
        emailJob?.cancel()
        emailJob = viewModelScope.launch {
            try {
                val response = requestEmailCode(email, current.mode)
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterEmail && now.mode == current.mode) {
                    _emailFlow.value = EmailFlowState.EnterCode(
                        mode = current.mode,
                        email = email,
                        resendAvailableAt = System.currentTimeMillis() + response.resendAfterSecs * 1000L,
                        expiresAt = response.expiresAt
                    )
                }
            } catch (e: CancellationException) {
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterEmail) _emailFlow.value = now.copy(sending = false)
                throw e
            } catch (e: Exception) {
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterEmail) {
                    if (closeOnLinkConflict(e, current.mode)) return@launch
                    _emailFlow.value = now.copy(sending = false, error = authFlowError(e))
                }
            }
        }
    }

    fun submitEmailVerify() {
        val current = _emailFlow.value as? EmailFlowState.EnterCode ?: return
        if (current.verifying || current.resending) return
        if (current.code.length != 6) {
            _emailFlow.value = current.copy(error = "Введите шестизначный код из письма.")
            return
        }
        _emailFlow.value = current.copy(verifying = true, error = null, notice = null)
        emailJob?.cancel()
        emailJob = viewModelScope.launch {
            try {
                when (current.mode) {
                    AuthMode.Login -> {
                        val response = authRemote.emailVerifyLogin(current.email, current.code)
                        auth.adoptSession(response)
                        if ((_emailFlow.value as? EmailFlowState.EnterCode)?.email == current.email) {
                            _emailFlow.value = EmailFlowState.Hidden
                        }
                        _authNotice.value = null
                    }
                    AuthMode.Link -> {
                        val list = backend.verifyEmailLink(current.email, current.code)
                        val now = _emailFlow.value
                        if (now is EmailFlowState.EnterCode && now.email == current.email) {
                            _identities.value = IdentitiesState.Loaded(list)
                            _emailFlow.value = EmailFlowState.Hidden
                            _authNotice.value = AuthNotice(
                                "Электронная почта привязана к аккаунту.",
                                isError = false
                            )
                        }
                    }
                }
            } catch (e: CancellationException) {
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterCode && now.email == current.email) {
                    _emailFlow.value = now.copy(verifying = false)
                }
                throw e
            } catch (e: Exception) {
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterCode && now.email == current.email) {
                    if (closeOnLinkConflict(e, current.mode)) return@launch
                    _emailFlow.value = now.copy(verifying = false, error = authFlowError(e))
                }
            }
        }
    }

    fun resendEmailCode() {
        val current = _emailFlow.value as? EmailFlowState.EnterCode ?: return
        if (current.resending || current.verifying) return
        if (System.currentTimeMillis() < current.resendAvailableAt) return
        _emailFlow.value = current.copy(resending = true, error = null, notice = null)
        emailJob?.cancel()
        emailJob = viewModelScope.launch {
            try {
                val response = requestEmailCode(current.email, current.mode)
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterCode && now.email == current.email) {
                    _emailFlow.value = now.copy(
                        code = "",
                        resending = false,
                        resendAvailableAt = System.currentTimeMillis() + response.resendAfterSecs * 1000L,
                        expiresAt = response.expiresAt,
                        error = null,
                        notice = "Новый код отправлен на ${current.email}."
                    )
                }
            } catch (e: CancellationException) {
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterCode && now.email == current.email) {
                    _emailFlow.value = now.copy(resending = false)
                }
                throw e
            } catch (e: Exception) {
                if (closeOnLinkConflict(e, current.mode)) return@launch
                val now = _emailFlow.value
                if (now is EmailFlowState.EnterCode && now.email == current.email) {
                    _emailFlow.value = now.copy(resending = false, error = authFlowError(e))
                }
            }
        }
    }

    /** Конфликты привязки (адрес уже занят) показываем баннером и закрываем диалог. */
    private fun closeOnLinkConflict(error: Throwable, mode: AuthMode): Boolean {
        if (mode != AuthMode.Link || error !is ApiException) return false
        if (error.code != "email_already_linked" && error.code != "email_belongs_to_other_account") return false
        _emailFlow.value = EmailFlowState.Hidden
        _authNotice.value = AuthNotice(error.message, isError = true)
        refreshIdentities()
        return true
    }

    fun backToEmailStep() {
        val current = _emailFlow.value as? EmailFlowState.EnterCode ?: return
        if (current.verifying || current.resending) return
        _emailFlow.value = EmailFlowState.EnterEmail(mode = current.mode, email = current.email)
    }

    fun cancelEmailFlow() {
        emailJob?.cancel()
        emailJob = null
        _emailFlow.value = EmailFlowState.Hidden
    }

    // ------------------------------------------------------------------
    // Управление связанными способами входа
    // ------------------------------------------------------------------

    fun requestUnlink(provider: String) {
        val loaded = _identities.value as? IdentitiesState.Loaded ?: return
        if (loaded.identities.size <= 1) return
        if (loaded.identities.none { it.provider == provider }) return
        if (authBusy()) return
        _authNotice.value = null
        _unlinkDialog.value = UnlinkDialogState(provider = provider)
    }

    fun cancelUnlinkDialog() {
        if (_unlinkDialog.value?.unlinking == true) return
        unlinkJob?.cancel()
        unlinkJob = null
        _unlinkDialog.value = null
    }

    fun confirmUnlink() {
        val dialog = _unlinkDialog.value ?: return
        if (dialog.unlinking) return
        _unlinkDialog.value = dialog.copy(unlinking = true, error = null)
        unlinkJob?.cancel()
        unlinkJob = viewModelScope.launch {
            try {
                val list = backend.unlinkIdentity(dialog.provider)
                _identities.value = IdentitiesState.Loaded(list)
                _unlinkDialog.value = null
                _authNotice.value = AuthNotice(
                    "Способ входа «${providerTitle(dialog.provider)}» отвязан.",
                    isError = false
                )
            } catch (e: CancellationException) {
                val now = _unlinkDialog.value
                if (now?.provider == dialog.provider) {
                    _unlinkDialog.value = now.copy(unlinking = false)
                }
                throw e
            } catch (e: Exception) {
                val now = _unlinkDialog.value
                if (now?.provider == dialog.provider) {
                    _unlinkDialog.value = now.copy(unlinking = false, error = authFlowError(e))
                    if (e is ApiException && e.code == "last_login_method") refreshIdentities()
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Устройства и аккаунт (0.5.0)
    // ------------------------------------------------------------------

    fun refresh() {
        if (refreshJob?.isActive == true) return
        val sequence = ++refreshSequence
        refreshJob = viewModelScope.launch {
            _refreshing.value = true
            try {
                repository.refresh()
                delay(400) // чтобы индикатор свайпа успел корректно скрыться
            } finally {
                if (sequence == refreshSequence) _refreshing.value = false
            }
        }
    }

    fun connect(computer: Computer) {
        connectionJob?.cancel()
        _controlReady.value = false
        connectionJob = viewModelScope.launch {
            remote.connect(computer).collect { _session.value = Session(computer, it) }
        }
    }

    fun disconnect() {
        connectionJob?.cancel()
        connectionJob = null
        _controlReady.value = false
        _session.value = null
    }

    /** Прикрепляет SurfaceViewRenderer к активному видеотреку (Stage 2). */
    fun attachRenderer(renderer: org.webrtc.VideoSink) = remote.attachRenderer(renderer)

    fun detachRenderer(renderer: org.webrtc.VideoSink) = remote.detachRenderer(renderer)

    /** Отправляет JSON-команду управления по WebRTC DataChannel `control`. */
    fun sendControl(json: String): Boolean = remote.sendControl(json)

    /**
     * Обновляет настройки просмотра, сохраняет их и сразу отправляет Host
     * `settings`-сообщение (FPS/качество/разрешение/битрейт применяются на лету).
     */
    fun updateViewerSettings(settings: ViewerSettings) {
        val normalized = settings.normalized()
        val previous = _viewerSettings.value
        _viewerSettings.value = normalized
        viewerSettingsStore.save(normalized)
        if (previous.stream != normalized.stream) {
            remote.setStreamSettings(streamSettingsJson(normalized.stream))
        }
    }

    fun signIn() {
        if (authBusy()) return
        _authNotice.value = null
        viewModelScope.launch { auth.signIn() }
    }

    fun signOut() {
        viewModelScope.launch { auth.signOut() }
    }

    fun startPairing() {
        // 0.7.1: двойное нажатие или повторный вызов, пока код уже создаётся
        // либо диалог с кодом открыт, не запускает второй запрос.
        if (!canStartPairing(_pairing.value)) return
        pairingJob?.cancel()
        _pairing.value = PairingUiState.Loading
        pairingJob = viewModelScope.launch {
            if (auth.state.value.user == null) {
                _pairing.value = PairingUiState.Error("Сначала войдите в аккаунт ZanshinDesk.")
                return@launch
            }
            try {
                val previous = computers.value
                val baselineIds = (previous as? ComputersState.Content)
                    ?.computers?.map { it.id }?.toSet().orEmpty()

                // Создаём код с безопасными данными этого телефона: Host покажет
                // имя и модель устройства рядом с компьютером.
                val code = backend.createPairingCode(androidClientDevice())
                _pairing.value = PairingUiState.Ready(code)

                // Ждём подтверждения привязки от backend, опрашивая список
                // компьютеров. Диалог закрывается только после того, как сервер
                // действительно вернул новый компьютер; при ошибке остаётся открыт.
                awaitPairingConfirmation(code, baselineIds)
            } catch (e: CancellationException) {
                throw e
            } catch (e: IOException) {
                _pairing.value = PairingUiState.Error(friendlyNetworkMessage(e))
            }
        }
    }

    /**
     * 0.7.1: опрос списка компьютеров, пока открыт диалог с кодом. При первом же
     * подтверждённом компьютер:
     *  - закрываем диалог и обновляем список (через repository.refresh()),
     *  - показываем уведомление «Компьютер успешно подключён».
     * Пока пользователь не закрыл диалог и идёт ожидание, ошибки сети не
     * считаются ошибкой привязки: Host мог ещё не успеть ввести код.
     */
    private suspend fun awaitPairingConfirmation(
        code: PairingCode,
        baselineIds: Set<String>
    ) {
        while (true) {
            delay(PAIRING_POLL_INTERVAL_MS)
            if (_pairing.value !is PairingUiState.Ready) return
            if (_pairing.value.let { (it as? PairingUiState.Ready)?.pairingCode?.code } != code.code) return
            if (auth.state.value.user == null) return

            try {
                repository.refresh()
            } catch (e: CancellationException) {
                throw e
            } catch (_: Exception) {
                continue
            }
            val current = computers.value
            if (current is ComputersState.Content) {
                val paired = findNewlyPairedComputer(current.computers, baselineIds)
                if (paired != null) {
                    if (_pairing.value is PairingUiState.Ready) {
                        _pairing.value = PairingUiState.Hidden
                    }
                    // Список уже обновлён выше; дополнительный refresh() не нужен,
                    // но он гарантирует свежий статус Online после входа Host.
                    refresh()
                    _authNotice.value = AuthNotice(
                        PAIRING_SUCCESS_MESSAGE,
                        isError = false
                    )
                    return
                }
            }
        }
    }

    fun cancelPairing() {
        pairingJob?.cancel()
        pairingJob = null
        _pairing.value = PairingUiState.Hidden
    }

    /** Скрывает разовое уведомление (например, после автозакрытия баннера). */
    fun clearAuthNotice() {
        _authNotice.value = null
    }

    fun requestDelete(computer: Computer) {
        deleteJob?.cancel()
        deleteJob = null
        _deleteTarget.value = DeleteDialogState(computer)
    }

    fun cancelDeleteDialog() {
        deleteJob?.cancel()
        deleteJob = null
        _deleteTarget.value = null
    }

    fun confirmDelete() {
        val target = _deleteTarget.value ?: return
        if (target.deleting) return
        deleteJob?.cancel()
        _deleteTarget.value = target.copy(deleting = true, error = null)
        deleteJob = viewModelScope.launch {
            try {
                backend.deleteComputer(target.computer.id)
                _deleteTarget.value = null
                refresh()
            } catch (e: CancellationException) {
                throw e
            } catch (e: IOException) {
                val current = _deleteTarget.value
                if (current != null && current.computer.id == target.computer.id) {
                    _deleteTarget.value = current.copy(
                        deleting = false,
                        error = friendlyNetworkMessage(e)
                    )
                }
            }
        }
    }

    companion object {
        const val AUTH_REDIRECT_SCHEME = "zanshindesk"
        const val AUTH_REDIRECT_HOST = "auth"
        const val AUTH_REDIRECT_PATH = "/callback"
    }
}
