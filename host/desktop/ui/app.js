/* ZanshinDesk Host — минимальный интерфейс привязки и статуса.
   Никаких секретов не хранится в JS/localStorage: адрес сервера задаётся
   только конфигурацией сборки и в интерфейсе не показывается. */
(function () {
  "use strict";

  const tauri = window.__TAURI__;
  const invoke = tauri && tauri.core && tauri.core.invoke;
  const listen = tauri && tauri.event && tauri.event.listen;

  /* Телефон считается активным, если приложение выходило на связь недавно:
     бэкенд обновляет clientLastActiveAt при создании кода привязки и при
     привязке компьютера с этого телефона. */
  const DEVICE_ACTIVE_WINDOW_MS = 120 * 1000;

  const $ = (id) => document.getElementById(id);

  const views = {
    pairing: $("view-pairing"),
    connected: $("view-connected"),
    error: $("view-error"),
  };

  const codeInput = $("code-input");
  const nameInput = $("name-input");
  const pairForm = $("pair-form");
  const pairSubmit = $("pair-submit");
  const pairNotice = $("pair-notice");
  const pairNoticeText = $("pair-notice-text");
  const pairTitle = $("pair-title");

  const presenceOrb = $("presence-orb");
  const statusPill = $("status-pill");
  const statusLabel = $("status-label");
  const statusDetail = $("status-detail");
  const computerName = $("computer-name");

  const deviceCard = $("device-card");
  const deviceName = $("device-name");
  const deviceBadge = $("device-badge");
  const deviceBadgeLabel = $("device-badge-label");
  const deviceMeta = $("device-meta");
  const deviceActivity = $("device-activity");
  const deviceLast = $("device-last");
  const deviceEmpty = $("device-empty");

  const infoState = $("info-state");
  const infoName = $("info-name");
  const infoServer = $("info-server");
  const infoSinceRow = $("info-since-row");
  const infoSince = $("info-since");
  const infoLastConnected = $("info-last-connected");
  const infoDeviceName = $("info-device-name");
  const infoDeviceModel = $("info-device-model");
  const infoDevicePlatform = $("info-device-platform");
  const infoDeviceOs = $("info-device-os");
  const infoDeviceActivity = $("info-device-activity");

  const streamCard = $("stream-card");
  const streamBadge = $("stream-badge");
  const streamBadgeLabel = $("stream-badge-label");
  const streamStatusText = $("stream-status");
  const streamMeta = $("stream-meta");
  const streamStats = $("stream-stats");
  const streamActions = document.querySelector(".stream-actions");
  const streamPause = $("stream-pause");
  const streamPauseIcon = $("stream-pause-icon");
  const streamPauseLabel = $("stream-pause-label");
  const streamHw = $("stream-hw");

  const unpairButton = $("unpair-button");
  const confirmBackdrop = $("confirm-backdrop");
  const confirmCancel = $("confirm-cancel");
  const confirmUnpair = $("confirm-unpair");
  const storageErrorText = $("storage-error-text");
  const storageRetry = $("storage-retry");
  const toast = $("toast");

  let currentStatus = null;
  let streamState = null;
  let streamPauseBusy = false;
  let pairingRequest = false;
  let unpairing = false;
  let localNotice = null;
  let noticeIsError = true;
  let sinceTimer = null;
  let toastTimer = null;

  /* ---------- Форматирование ---------- */

  function formatCode(raw) {
    const compact = String(raw || "")
      .toUpperCase()
      .replace(/[^A-Z0-9]/g, "")
      .slice(0, 8);
    return compact.length > 4 ? compact.slice(0, 4) + "-" + compact.slice(4) : compact;
  }

  function compactCode(value) {
    return String(value || "")
      .toUpperCase()
      .replace(/[^A-Z0-9]/g, "");
  }

  function pad2(value) {
    return String(value).padStart(2, "0");
  }

  function formatDateTime(ms) {
    const value = Number(ms);
    if (!Number.isFinite(value) || value <= 0) return "—";
    const date = new Date(value);
    if (Number.isNaN(date.getTime())) return "—";
    return (
      pad2(date.getDate()) +
      "." +
      pad2(date.getMonth() + 1) +
      "." +
      date.getFullYear() +
      ", " +
      pad2(date.getHours()) +
      ":" +
      pad2(date.getMinutes())
    );
  }

  function formatDuration(ms) {
    const total = Math.max(0, Math.floor(ms / 1000));
    if (total < 5) return "только что";
    if (total < 60) return total + " с";
    const minutes = Math.floor(total / 60);
    if (minutes < 60) return minutes + " мин";
    const hours = Math.floor(minutes / 60);
    const rest = minutes % 60;
    return rest > 0 ? hours + " ч " + rest + " мин" : hours + " ч";
  }

  /* Относительное время последней активности телефона: свежие значения
     показываем «только что / N с назад / N мин назад», старые — точной датой. */
  function formatActivity(ms) {
    const value = Number(ms);
    if (!Number.isFinite(value) || value <= 0) return "—";
    const elapsed = Date.now() - value;
    if (elapsed < 0) return "только что";
    if (elapsed < 5 * 1000) return "только что";
    if (elapsed < 60 * 1000) return Math.floor(elapsed / 1000) + " с назад";
    if (elapsed < 60 * 60 * 1000) return Math.floor(elapsed / 60000) + " мин назад";
    if (elapsed < 24 * 60 * 60 * 1000) return Math.floor(elapsed / 3600000) + " ч назад";
    return formatDateTime(value);
  }

  function stateText(state) {
    switch (state) {
      case "online":
        return "В сети";
      case "connecting":
        return "Подключение…";
      case "reconnecting":
        return "Переподключение…";
      default:
        return "—";
    }
  }

  /* Безопасная нормализация того, что пришло из статуса Host. */
  function readDevice(payload) {
    const raw = payload && payload.clientDevice;
    if (!raw || typeof raw !== "object") return null;
    const pick = (value) => {
      const text = typeof value === "string" ? value.trim() : "";
      return text || null;
    };
    const device = {
      name: pick(raw.name),
      model: pick(raw.model),
      platform: pick(raw.platform),
      osVersion: pick(raw.osVersion),
    };
    if (!device.name && !device.model && !device.platform && !device.osVersion) return null;
    return device;
  }

  function platformLabel(platform) {
    if (!platform) return null;
    const lower = platform.toLowerCase();
    if (lower === "android") return "Android";
    return platform.charAt(0).toUpperCase() + platform.slice(1);
  }

  function deviceDisplayName(device) {
    if (!device) return "Телефон Android";
    return device.name || device.model || "Телефон Android";
  }

  function deviceMetaText(device) {
    const parts = [];
    const platform = platformLabel(device && device.platform);
    if (platform) parts.push(platform);
    else parts.push("Android");
    if (device && device.osVersion) parts.push(device.osVersion);
    else if (device && device.model && device.model !== device.name) parts.push(device.model);
    return parts.join(" · ");
  }

  function isDeviceOnline(payload, device) {
    if (!device) return false;
    const activeAt = Number(payload.clientLastActiveAt || 0);
    if (!activeAt) return false;
    const elapsed = Date.now() - activeAt;
    return payload.computerConnected === true && elapsed >= 0 && elapsed <= DEVICE_ACTIVE_WINDOW_MS;
  }

  /* ---------- Уведомления ---------- */

  function showNotice(message, isError) {
    localNotice = message;
    noticeIsError = !!isError;
  }

  function clearLocalNotice() {
    localNotice = null;
  }

  function renderNotice(state, payload) {
    let message = null;
    let isError = false;
    if (localNotice) {
      message = localNotice;
      isError = noticeIsError;
    } else if (state === "unlinked" && payload && payload.message) {
      message = payload.message;
      isError = false;
    } else if (state === "unpaired" && payload && payload.notice) {
      message = payload.notice;
      isError = true;
    }
    if (message) {
      pairNoticeText.textContent = message;
      pairNotice.classList.toggle("is-error", isError);
      pairNotice.hidden = false;
    } else {
      pairNotice.hidden = true;
    }
  }

  function showToast(message) {
    if (!message) return;
    toast.textContent = message;
    toast.hidden = false;
    // Перезапуск анимации появления.
    toast.style.animation = "none";
    void toast.offsetWidth;
    toast.style.animation = "";
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => {
      toast.hidden = true;
    }, 4200);
  }

  /* ---------- Отрисовка состояний ---------- */

  function showView(name) {
    Object.keys(views).forEach((key) => {
      views[key].hidden = key !== name;
    });
  }

  function setPairingBusy(busy) {
    const disabled = busy;
    codeInput.disabled = disabled;
    nameInput.disabled = disabled;
    pairSubmit.disabled = disabled;
    pairSubmit.classList.toggle("loading", disabled);
    pairSubmit.querySelector(".btn-label").textContent = disabled ? "Привязываем…" : "Привязать компьютер";
  }

  function stopSinceTimer() {
    if (sinceTimer !== null) {
      window.clearInterval(sinceTimer);
      sinceTimer = null;
    }
  }

  function startSinceTimer() {
    stopSinceTimer();
    sinceTimer = window.setInterval(renderLiveTimes, 1000);
  }

  function renderLiveTimes() {
    const payload = currentStatus;
    if (!payload || !["connecting", "online", "reconnecting"].includes(payload.state)) {
      stopSinceTimer();
      return;
    }

    if (payload.state === "online") {
      const elapsed = Date.now() - Number(payload.connectedSinceMs || Date.now());
      infoSince.textContent = formatDuration(elapsed);
    }

    const device = readDevice(payload);
    if (device) {
      const activeAt = Number(payload.clientLastActiveAt || 0);
      const online = isDeviceOnline(payload, device);
      deviceActivity.textContent = "Последняя активность: " + formatActivity(activeAt);
      infoDeviceActivity.textContent = activeAt ? formatDateTime(activeAt) : "—";
      if (!online && activeAt) {
        deviceLast.textContent = "Последнее подключение: " + formatDateTime(activeAt);
        deviceLast.hidden = false;
      } else {
        deviceLast.hidden = true;
      }
    }
  }

  function renderPairing(payload) {
    showView("pairing");
    codeInput.value = "";
    const busy = pairingRequest || (payload && payload.state === "pairing");
    if (payload && payload.state === "pairing") {
      pairTitle.textContent = "Привязываем…";
      renderNotice("pairing", null);
    } else {
      pairTitle.textContent = "Подключите компьютер";
      renderNotice(payload ? payload.state : "unpaired", payload);
    }
    setPairingBusy(busy);
  }

  function renderDevice(payload) {
    const device = readDevice(payload);
    const activeAt = Number(payload.clientLastActiveAt || 0);

    if (!device) {
      deviceCard.dataset.state = "unknown";
      deviceBadge.dataset.state = "unknown";
      deviceBadgeLabel.textContent = "Нет данных";
      deviceName.textContent = "Телефон Android";
      deviceMeta.textContent = "Android";
      deviceActivity.textContent = "Последняя активность: —";
      deviceLast.hidden = true;
      deviceEmpty.hidden = false;
      infoDeviceName.textContent = "—";
      infoDeviceModel.textContent = "—";
      infoDevicePlatform.textContent = "—";
      infoDeviceOs.textContent = "—";
      infoDeviceActivity.textContent = "—";
      return;
    }

    const online = isDeviceOnline(payload, device);
    deviceEmpty.hidden = true;
    deviceName.textContent = deviceDisplayName(device);
    deviceMeta.textContent = deviceMetaText(device);
    deviceActivity.textContent = "Последняя активность: " + formatActivity(activeAt);
    deviceCard.dataset.state = online ? "online" : "offline";
    deviceBadge.dataset.state = online ? "online" : "offline";
    deviceBadgeLabel.textContent = online ? "В сети" : "Не в сети";
    if (!online && activeAt) {
      deviceLast.textContent = "Последнее подключение: " + formatDateTime(activeAt);
      deviceLast.hidden = false;
    } else {
      deviceLast.hidden = true;
    }

    infoDeviceName.textContent = device.name || device.model || "—";
    infoDeviceModel.textContent = device.model || "—";
    infoDevicePlatform.textContent = platformLabel(device.platform) || "—";
    infoDeviceOs.textContent = device.osVersion || "—";
    infoDeviceActivity.textContent = activeAt ? formatDateTime(activeAt) : "—";
  }

  function renderConnected(payload) {
    const state = payload.state; // connecting | online | reconnecting
    showView("connected");
    codeInput.value = "";

    const name = payload.computerName || "Компьютер";
    const server = payload.server || "";
    computerName.textContent = name;
    infoName.textContent = name;
    infoServer.textContent = server || "—";
    infoLastConnected.textContent = formatDateTime(payload.lastConnectedAt);

    statusPill.dataset.state = state;
    presenceOrb.dataset.state = state;
    statusLabel.textContent = stateText(state);
    infoState.textContent = stateText(state);

    statusDetail.classList.toggle("is-warn", state === "reconnecting");
    if (state === "reconnecting") {
      const attempt = Number(payload.attempt || 1);
      const retry = Number(payload.retryInSecs || 1);
      const parts = ["Попытка " + attempt + " · следующая через " + retry + " с"];
      if (payload.message) parts.push(payload.message);
      statusDetail.textContent = parts.join(". ");
      statusDetail.hidden = false;
    } else {
      statusDetail.textContent = "";
      statusDetail.hidden = true;
    }

    if (state === "online") {
      infoSinceRow.hidden = false;
      const elapsed = Date.now() - Number(payload.connectedSinceMs || Date.now());
      infoSince.textContent = formatDuration(elapsed);
    } else {
      infoSinceRow.hidden = true;
      infoSince.textContent = "—";
    }

    renderDevice(payload);
    startSinceTimer();
  }

  /* ---------- Удалённый рабочий стол (WebRTC-трансляция) ---------- */

  function formatKbps(kbps) {
    const value = Number(kbps);
    if (!Number.isFinite(value) || value <= 0) return "—";
    return value >= 1000 ? (value / 1000).toFixed(1).replace(".", ",") + " Мбит/с" : value + " кбит/с";
  }

  function setStreamLines(metaText, statsText) {
    if (metaText) {
      streamMeta.textContent = metaText;
      streamMeta.hidden = false;
    } else {
      streamMeta.textContent = "";
      streamMeta.hidden = true;
    }
    if (statsText) {
      streamStats.textContent = statsText;
      streamStats.hidden = false;
    } else {
      streamStats.textContent = "";
      streamStats.hidden = true;
    }
  }

  function setStreamEncoder(encoder, hardware) {
    if (encoder) {
      streamHw.textContent = (hardware ? "Аппаратный · " : "Программный · ") + encoder;
      streamHw.dataset.hw = hardware ? "true" : "false";
      streamHw.hidden = false;
    } else {
      streamHw.textContent = "";
      streamHw.hidden = true;
    }
  }

  function renderStream(raw) {
    const status = raw && typeof raw === "object" ? raw : { state: "idle" };
    streamState = status;
    const state = status.state || "idle";

    let cardState = "idle";
    let badgeState = "idle";
    let badgeText = "Ожидание";
    let statusText = "Ожидание подключения телефона…";
    let metaText = "";
    let statsText = "";
    let encoder = status.encoder || null;
    let hardware = status.hardware === true;
    let showPause = false;
    const paused = status.paused === true;

    switch (state) {
      case "connecting": {
        cardState = "connecting";
        badgeState = "connecting";
        badgeText = "Сигнализация";
        const attempt = Number(status.attempt || 0);
        const retry = Number(status.retryInSecs || 0);
        statusText =
          (status.message || "Подключение к серверу сигнализации…") +
          (attempt > 0 && retry > 0 ? " Попытка " + attempt + ", повтор через " + retry + " с." : "");
        break;
      }
      case "ready": {
        cardState = "ready";
        badgeState = paused ? "paused" : "ready";
        badgeText = paused ? "Пауза" : "Готов";
        statusText = paused
          ? "Передача приостановлена. Нажмите «Возобновить передачу», чтобы телефон снова видел экран."
          : "Ожидание подключения телефона. Экран начнёт передаваться, когда вы откроете рабочий стол в приложении ZanshinDesk.";
        showPause = true;
        break;
      }
      case "negotiating": {
        cardState = "negotiating";
        badgeState = "negotiating";
        badgeText = "Соединение";
        statusText = "Телефон подключается… Согласовываем защищённое соединение.";
        showPause = true;
        break;
      }
      case "streaming": {
        cardState = "streaming";
        badgeState = paused ? "paused" : "streaming";
        badgeText = paused ? "Пауза" : "В эфире";
        statusText = paused
          ? "Передача приостановлена. Телефон подключён и ждёт возобновления."
          : "Телефон подключён — экран передаётся напрямую.";
        const width = Number(status.width || 0);
        const height = Number(status.height || 0);
        const fps = Number(status.fps || 0);
        const targetFps = Number(status.targetFps || 0);
        const bitrate = Number(status.bitrateKbps || 0);
        const targetBitrate = Number(status.targetBitrateKbps || 0);
        const parts = [];
        if (width > 0 && height > 0) parts.push(width + "×" + height);
        if (fps > 0) parts.push(fps.toFixed(1).replace(".", ",") + " FPS" + (targetFps > 0 ? " из " + targetFps : ""));
        if (bitrate > 0) {
          parts.push(formatKbps(bitrate) + (targetBitrate > 0 ? " (цель " + formatKbps(targetBitrate) + ")" : ""));
        }
        metaText = parts.join(" · ");

        const stats = [];
        if (Number.isFinite(Number(status.rttMs)) && Number(status.rttMs) > 0) stats.push("RTT " + Number(status.rttMs) + " мс");
        if (Number(status.frames || 0) > 0) stats.push("кадров: " + Number(status.frames));
        if (Number(status.dropped || 0) > 0) stats.push("пропущено: " + Number(status.dropped));
        if (Number(status.availableBitrateKbps || 0) > 0) stats.push("канал ≈ " + formatKbps(status.availableBitrateKbps));
        statsText = stats.join(" · ");
        showPause = true;
        break;
      }
      case "error": {
        cardState = "error";
        badgeState = "error";
        badgeText = "Ошибка";
        statusText = status.message || "Не удалось запустить захват экрана. Повторяем попытку…";
        showPause = false;
        break;
      }
      case "idle":
      default:
        break;
    }

    streamCard.dataset.state = cardState;
    streamBadge.dataset.state = badgeState;
    streamBadgeLabel.textContent = badgeText;
    streamStatusText.textContent = statusText;
    setStreamLines(metaText, statsText);
    setStreamEncoder(encoder, hardware);
    streamPause.hidden = !showPause;
    streamPause.disabled = streamPauseBusy;
    streamPause.classList.toggle("loading", streamPauseBusy);
    streamPauseLabel.textContent = paused ? "Возобновить передачу" : "Приостановить передачу";
    streamPauseIcon.setAttribute("d", paused ? "M8.5 6.2v11.6l9-5.8-9-5.8z" : "M9 6v12M15 6v12");
    streamPause.setAttribute("aria-pressed", paused ? "true" : "false");
    if (streamActions) streamActions.dataset.empty = showPause || !streamHw.hidden ? "false" : "true";
  }

  streamPause.addEventListener("click", async () => {
    if (streamPauseBusy || !streamState) return;
    const nextPaused = !(streamState.paused === true);
    streamPauseBusy = true;
    streamPause.disabled = true;
    streamPause.classList.add("loading");
    try {
      await invoke("set_stream_paused", { paused: nextPaused });
      // Следующее событие stream-status обновит карточку; на случай задержки
      // сразу отражаем намерение локально.
      if (streamState) renderStream(Object.assign({}, streamState, { paused: nextPaused }));
    } catch (error) {
      showToast(
        typeof error === "string" ? error : (error && error.message) || "Не удалось изменить состояние передачи."
      );
    } finally {
      streamPauseBusy = false;
      streamPause.disabled = false;
      streamPause.classList.remove("loading");
      if (streamState) renderStream(streamState);
    }
  });

  function renderStorageError(payload) {
    showView("error");
    codeInput.value = "";
    storageErrorText.textContent =
      (payload && payload.message) || "Не удалось обратиться к Windows Credential Manager.";
  }

  function render(payload) {
    if (!payload || !payload.state) return;
    const previous = currentStatus;
    currentStatus = payload;

    if (payload.state !== "pairing" && pairingRequest) {
      // Команда завершилась (успехом или ошибкой) — снимаем локальную блокировку.
      pairingRequest = false;
    }

    switch (payload.state) {
      case "unpaired":
      case "pairing":
      case "unlinked":
        stopSinceTimer();
        if (previous && previous.state !== payload.state) {
          // Статус изменился — локальная ошибка формы больше не актуальна.
          clearLocalNotice();
        }
        if (payload.state === "unlinked" || payload.state === "unpaired") {
          unpairing = false;
          closeConfirm();
        }
        renderPairing(payload);
        break;
      case "connecting":
      case "online":
      case "reconnecting":
        clearLocalNotice();
        renderConnected(payload);
        break;
      case "storageError":
        stopSinceTimer();
        renderStorageError(payload);
        break;
      default:
        renderPairing(payload);
    }
  }

  /* ---------- Привязка ---------- */

  codeInput.addEventListener("input", () => {
    const formatted = formatCode(codeInput.value);
    if (codeInput.value !== formatted) codeInput.value = formatted;
    if (pairNotice.hidden === false && noticeIsError) {
      clearLocalNotice();
      renderNotice(currentStatus ? currentStatus.state : "unpaired", currentStatus);
    }
  });

  nameInput.addEventListener("input", () => {
    if (localNotice) {
      clearLocalNotice();
      renderNotice(currentStatus ? currentStatus.state : "unpaired", currentStatus);
    }
  });

  pairForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (pairingRequest || (currentStatus && currentStatus.state === "pairing")) return;

    const code = compactCode(codeInput.value);
    const name = nameInput.value.trim();

    if (code.length !== 8) {
      showNotice("Введите код из 8 символов, например K7M2-PQ9X.", true);
      renderNotice("unpaired", null);
      codeInput.focus();
      return;
    }

    clearLocalNotice();
    pairingRequest = true;
    renderNotice("pairing", null);
    pairTitle.textContent = "Привязываем…";
    setPairingBusy(true);

    try {
      await invoke("pair", { code: formatCode(code), name });
      pairingRequest = false;
    } catch (error) {
      pairingRequest = false;
      const message =
        typeof error === "string" ? error : (error && error.message) || "Не удалось привязать компьютер.";
      showNotice(message, true);
      pairTitle.textContent = "Подключите компьютер";
      setPairingBusy(false);
      renderNotice("unpaired", null);
    }
  });

  /* ---------- Отвязка ---------- */

  function openConfirm() {
    if (unpairing) return;
    confirmBackdrop.hidden = false;
    confirmCancel.focus();
  }

  function closeConfirm() {
    if (unpairing) return;
    confirmBackdrop.hidden = true;
  }

  function setUnpairing(busy) {
    unpairing = busy;
    confirmUnpair.disabled = busy;
    confirmCancel.disabled = busy;
    confirmUnpair.classList.toggle("loading", busy);
    confirmUnpair.querySelector(".btn-label").textContent = busy ? "Отвязываем…" : "Отвязать";
  }

  unpairButton.addEventListener("click", openConfirm);
  confirmCancel.addEventListener("click", closeConfirm);
  confirmBackdrop.addEventListener("click", (event) => {
    if (event.target === confirmBackdrop) closeConfirm();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key === "Escape" && !confirmBackdrop.hidden) closeConfirm();
  });

  confirmUnpair.addEventListener("click", async () => {
    if (unpairing) return;
    setUnpairing(true);
    try {
      await invoke("unpair");
      setUnpairing(false);
      unpairing = false;
      confirmBackdrop.hidden = true;
    } catch (error) {
      unpairing = false;
      setUnpairing(false);
      showToast(
        typeof error === "string" ? error : (error && error.message) || "Не удалось отвязать компьютер."
      );
    }
  });

  storageRetry.addEventListener("click", async () => {
    storageRetry.disabled = true;
    try {
      await invoke("unpair");
      render({ state: "unpaired" });
    } catch (error) {
      storageRetry.disabled = false;
      showToast(
        typeof error === "string" ? error : (error && error.message) || "Не удалось вернуться к привязке."
      );
    }
  });

  /* ---------- Запуск ---------- */

  async function init() {
    setUnpairing(false);

    if (!invoke) {
      showView("pairing");
      showNotice("Откройте ZanshinDesk Host как приложение: интерфейс работает только внутри него.", true);
      renderNotice("unpaired", null);
      return;
    }

    if (listen) {
      await listen("host-status", (event) => {
        render(event.payload);
      });
      await listen("stream-status", (event) => {
        renderStream(event.payload);
      });
    }

    try {
      const initial = await invoke("get_status");
      render(initial);
      if (initial && ["connecting", "online", "reconnecting"].includes(initial.state)) {
        try {
          renderStream(await invoke("get_stream_status"));
        } catch (_) {
          /* поток ещё не запущен — карточка останется в состоянии ожидания */
        }
      }
    } catch (_) {
      showView("pairing");
      showNotice("Не удалось получить состояние приложения. Перезапустите ZanshinDesk Host.", true);
      renderNotice("unpaired", null);
    }
  }

  init();
})();
