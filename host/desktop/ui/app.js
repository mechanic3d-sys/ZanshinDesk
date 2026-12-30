/* ZanshinDesk Host — минимальный интерфейс привязки и статуса.
   Никаких секретов не хранится в JS/localStorage: в localStorage лежит только
   последний адрес сервера (удобство повторной привязки). */
(function () {
  "use strict";

  const tauri = window.__TAURI__;
  const invoke = tauri && tauri.core && tauri.core.invoke;
  const listen = tauri && tauri.event && tauri.event.listen;

  const SERVER_KEY = "zanshin.host.server";
  const DEFAULT_SERVER = "http://127.0.0.1:8080";

  const $ = (id) => document.getElementById(id);

  const views = {
    pairing: $("view-pairing"),
    connected: $("view-connected"),
    error: $("view-error"),
  };

  const codeInput = $("code-input");
  const nameInput = $("name-input");
  const serverInput = $("server-input");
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
  const computerServer = $("computer-server");
  const infoState = $("info-state");
  const infoName = $("info-name");
  const infoServer = $("info-server");
  const infoSinceRow = $("info-since-row");
  const infoSince = $("info-since");

  const unpairButton = $("unpair-button");
  const confirmBackdrop = $("confirm-backdrop");
  const confirmCancel = $("confirm-cancel");
  const confirmUnpair = $("confirm-unpair");
  const storageErrorText = $("storage-error-text");
  const storageRetry = $("storage-retry");
  const toast = $("toast");

  let currentStatus = null;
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
    serverInput.disabled = disabled;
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

  function updateSince() {
    if (!currentStatus || currentStatus.state !== "online") {
      stopSinceTimer();
      return;
    }
    const elapsed = Date.now() - Number(currentStatus.connectedSinceMs || Date.now());
    infoSince.textContent = formatDuration(elapsed);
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

  function renderConnected(payload) {
    const state = payload.state; // connecting | online | reconnecting
    showView("connected");
    codeInput.value = "";

    const name = payload.computerName || "Компьютер";
    const server = payload.server || "";
    computerName.textContent = name;
    computerServer.textContent = server;
    infoName.textContent = name;
    infoServer.textContent = server;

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
      updateSince();
      stopSinceTimer();
      sinceTimer = window.setInterval(updateSince, 1000);
    } else {
      stopSinceTimer();
      infoSinceRow.hidden = true;
      infoSince.textContent = "—";
    }
  }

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

  function serverFromStorage() {
    try {
      const saved = window.localStorage.getItem(SERVER_KEY);
      return saved && saved.trim() ? saved.trim() : DEFAULT_SERVER;
    } catch (_) {
      return DEFAULT_SERVER;
    }
  }

  function rememberServer(value) {
    try {
      window.localStorage.setItem(SERVER_KEY, value);
    } catch (_) {
      // localStorage может быть недоступен — не критично.
    }
  }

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

  serverInput.addEventListener("input", () => {
    if (localNotice) {
      clearLocalNotice();
      renderNotice(currentStatus ? currentStatus.state : "unpaired", currentStatus);
    }
  });

  pairForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    if (pairingRequest || (currentStatus && currentStatus.state === "pairing")) return;

    const code = compactCode(codeInput.value);
    const server = serverInput.value.trim();
    const name = nameInput.value.trim();

    if (code.length !== 8) {
      showNotice("Введите код из 8 символов, например K7M2-PQ9X.", true);
      renderNotice("unpaired", null);
      codeInput.focus();
      return;
    }
    if (!server) {
      showNotice("Укажите адрес сервера ZanshinDesk, например https://api.example.com.", true);
      renderNotice("unpaired", null);
      serverInput.focus();
      return;
    }

    clearLocalNotice();
    pairingRequest = true;
    renderNotice("pairing", null);
    pairTitle.textContent = "Привязываем…";
    setPairingBusy(true);

    try {
      await invoke("pair", { server, code: formatCode(code), name });
      pairingRequest = false;
      rememberServer(server);
    } catch (error) {
      pairingRequest = false;
      const message = typeof error === "string" ? error : (error && error.message) || "Не удалось привязать компьютер.";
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
      showToast(typeof error === "string" ? error : (error && error.message) || "Не удалось отвязать компьютер.");
    }
  });

  storageRetry.addEventListener("click", async () => {
    storageRetry.disabled = true;
    try {
      await invoke("unpair");
      render({ state: "unpaired" });
    } catch (error) {
      storageRetry.disabled = false;
      showToast(typeof error === "string" ? error : (error && error.message) || "Не удалось вернуться к привязке.");
    }
  });

  /* ---------- Запуск ---------- */

  async function init() {
    serverInput.value = serverFromStorage();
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
    }

    try {
      const initial = await invoke("get_status");
      render(initial);
    } catch (_) {
      showView("pairing");
      showNotice("Не удалось получить состояние приложения. Перезапустите ZanshinDesk Host.", true);
      renderNotice("unpaired", null);
    }
  }

  init();
})();
