const invoke = window.__TAURI__.core.invoke;
const $ = (id) => document.getElementById(id);
const labels = { online: "В сети", connecting: "Подключение…", offline: "Не в сети" };
let actionError = "";
let confirmUnlink = false;
let serverFilled = false;

async function refresh() {
  const state = await invoke("get_state");
  $("pair").hidden = state.paired;
  $("device").hidden = !state.paired;
  $("computer").textContent = state.computerName;
  $("status").textContent = labels[state.status] ?? "";
  $("device").dataset.status = state.status;
  $("message").textContent = actionError || state.message;
  if (!serverFilled && state.server) {
    $("server").value = state.server;
    serverFilled = true;
  }
}

async function run(button, command, args) {
  button.disabled = true;
  actionError = "";
  try {
    await invoke(command, args);
  } catch (error) {
    actionError = String(error);
  }
  button.disabled = false;
  await refresh();
}

$("pair").addEventListener("submit", (event) => {
  event.preventDefault();
  run($("submit"), "pair", {
    server: $("server").value,
    code: $("code").value,
    name: $("name").value,
  }).then(() => ($("code").value = ""));
});

$("unlink").addEventListener("click", () => {
  const button = $("unlink");
  if (!confirmUnlink) {
    confirmUnlink = true;
    button.textContent = "Нажмите ещё раз для отвязки";
    setTimeout(() => {
      confirmUnlink = false;
      button.textContent = "Отвязать компьютер";
    }, 4000);
    return;
  }
  confirmUnlink = false;
  button.textContent = "Отвязать компьютер";
  run(button, "unlink");
});

refresh();
setInterval(refresh, 1000);
