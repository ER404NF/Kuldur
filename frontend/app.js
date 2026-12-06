(() => {
  "use strict";

  const elements = {
    connection: document.querySelector("#connection"),
    connectionLabel: document.querySelector("#connection-label"),
    messages: document.querySelector("#messages"),
    welcome: document.querySelector("#welcome"),
    composer: document.querySelector("#composer"),
    input: document.querySelector("#input"),
    send: document.querySelector("#send"),
    cancel: document.querySelector("#cancel"),
    runState: document.querySelector("#run-state"),
    terminal: document.querySelector("#terminal-output"),
    code: document.querySelector("#code-output"),
    research: document.querySelector("#research-output"),
    clearWork: document.querySelector("#clear-work"),
    dialog: document.querySelector("#confirmation"),
    confirmReason: document.querySelector("#confirm-reason"),
    confirmAction: document.querySelector("#confirm-action"),
    humanRequired: document.querySelector("#human-required"),
    approve: document.querySelector("#approve"),
    decline: document.querySelector("#decline"),
    openPermissions: document.querySelector("#open-permissions"),
    permissionsDialog: document.querySelector("#permissions-dialog"),
    permissionsForm: document.querySelector("#permissions-form"),
    permissionsLoading: document.querySelector("#permissions-loading"),
    permissionsContent: document.querySelector("#permissions-content"),
    permissionsStatus: document.querySelector("#permissions-status"),
    savePermissions: document.querySelector("#save-permissions"),
    autoApprove: document.querySelector("#auto-approve"),
    areas: document.querySelector("#area-permissions"),
    folders: document.querySelector("#folder-permissions"),
    addFolder: document.querySelector("#add-folder"),
    closePermissions: document.querySelector("#close-permissions"),
    cancelPermissions: document.querySelector("#cancel-permissions"),
    folderTemplate: document.querySelector("#folder-template"),
    loginDialog: document.querySelector("#login-dialog"),
    loginForm: document.querySelector("#login-form"),
    loginToken: document.querySelector("#login-token"),
    loginError: document.querySelector("#login-error"),
    template: document.querySelector("#message-template"),
  };

  const state = {
    socket: null,
    connected: false,
    running: false,
    cancelling: false,
    reconnectTimer: null,
    reconnectDelay: 800,
    currentAssistant: null,
    pendingConfirmation: null,
    permissions: null,
    counts: { terminal: 0, code: 0, research: 0 },
  };

  function setConnection(kind, label) {
    elements.connection.dataset.state = kind;
    elements.connectionLabel.textContent = label;
    state.connected = kind === "connected";
    elements.send.disabled = !state.connected || state.running;
  }

  function setRunning(running) {
    state.running = running;
    if (!running) state.cancelling = false;
    elements.runState.hidden = !running;
    elements.send.disabled = !state.connected || running;
    elements.input.disabled = running;
    if (!running) {
      state.currentAssistant = null;
      elements.input.disabled = false;
      elements.input.focus();
    }
  }

  function connect() {
    window.clearTimeout(state.reconnectTimer);
    setConnection("connecting", "Connecting");
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(`${protocol}//${window.location.host}/ws`);
    state.socket = socket;

    socket.addEventListener("open", () => {
      state.reconnectDelay = 800;
      setConnection("connected", "Local · connected");
    });

    socket.addEventListener("message", (message) => {
      try {
        handleEvent(JSON.parse(message.data));
      } catch (error) {
        addMessage("error", `Could not read a server event: ${error.message}`);
      }
    });

    socket.addEventListener("close", () => {
      setConnection("error", "Disconnected");
      setRunning(false);
      closeConfirmation(false);
      state.reconnectTimer = window.setTimeout(initialize, state.reconnectDelay);
      state.reconnectDelay = Math.min(state.reconnectDelay * 1.7, 8000);
    });

    socket.addEventListener("error", () => socket.close());
  }

  function send(payload) {
    if (state.socket?.readyState !== WebSocket.OPEN) return false;
    state.socket.send(JSON.stringify(payload));
    return true;
  }

  async function initialize() {
    window.clearTimeout(state.reconnectTimer);
    try {
      const response = await fetch("/api/auth", { cache: "no-store" });
      if (!response.ok) throw new Error(`server returned ${response.status}`);
      const auth = await response.json();
      if (auth.required && !auth.authenticated) {
        setConnection("error", "Locked");
        if (!elements.loginDialog.open) elements.loginDialog.showModal();
        elements.loginToken.focus();
        return;
      }
      if (elements.loginDialog.open) elements.loginDialog.close();
      if (!state.socket || state.socket.readyState >= WebSocket.CLOSING) connect();
    } catch (error) {
      setConnection("error", "Server unavailable");
      state.reconnectTimer = window.setTimeout(initialize, state.reconnectDelay);
      state.reconnectDelay = Math.min(state.reconnectDelay * 1.7, 8000);
    }
  }

  async function unlock(token) {
    const response = await fetch("/api/login", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token }),
    });
    if (!response.ok) throw new Error((await response.text()) || "Access token was rejected.");
    elements.loginToken.value = "";
    elements.loginError.hidden = true;
    elements.loginDialog.close();
    state.reconnectDelay = 800;
    await initialize();
  }

  function addMessage(kind, text = "") {
    elements.welcome?.remove();
    const node = elements.template.content.firstElementChild.cloneNode(true);
    node.classList.add(kind);
    node.querySelector(".message-meta").textContent = kind === "user" ? "You" : kind === "assistant" ? "Forge" : kind;
    node.querySelector(".message-body").textContent = text;
    elements.messages.append(node);
    elements.messages.scrollTop = elements.messages.scrollHeight;
    return node.querySelector(".message-body");
  }

  function appendAssistantToken(text) {
    if (!state.currentAssistant) state.currentAssistant = addMessage("assistant");
    state.currentAssistant.textContent += text;
    elements.messages.scrollTop = elements.messages.scrollHeight;
  }

  function updateCount(view) {
    state.counts[view] += 1;
    document.querySelector(`#${view}-count`).textContent = String(state.counts[view]);
  }

  function revealOutput(view) {
    document.querySelector(`#panel-${view} .empty-state`)?.setAttribute("hidden", "");
  }

  function handleEvent(event) {
    switch (event.type) {
      case "chat_token":
        appendAssistantToken(event.text);
        break;
      case "tool_call":
        addMessage("activity", `Tool · ${event.name}`);
        break;
      case "tool_result":
        if (event.text.startsWith("ERROR")) addMessage("error", event.text);
        break;
      case "terminal_output":
        revealOutput("terminal");
        elements.terminal.textContent += event.text;
        elements.terminal.parentElement.scrollTop = elements.terminal.parentElement.scrollHeight;
        updateCount("terminal");
        break;
      case "code_edit":
        revealOutput("code");
        addDiff(event.path, event.diff);
        updateCount("code");
        break;
      case "research_step":
        revealOutput("research");
        addResearchStep(event);
        updateCount("research");
        break;
      case "confirm_request":
        showConfirmation(event);
        break;
      case "error":
        addMessage("error", event.message);
        break;
      case "step_limit":
        addMessage("error", `Forge stopped after ${event.steps} tool steps.`);
        break;
      case "done":
        setRunning(false);
        break;
      default:
        break;
    }
  }

  function addDiff(path, diff) {
    const card = document.createElement("details");
    card.className = "diff-card";
    card.open = true;
    const summary = document.createElement("summary");
    summary.textContent = path;
    const pre = document.createElement("pre");
    pre.textContent = diff || "No textual difference.";
    card.append(summary, pre);
    elements.code.prepend(card);
  }

  function addResearchStep(event) {
    const card = document.createElement("article");
    card.className = "research-card";
    const label = document.createElement("strong");
    label.textContent = event.action;
    const detail = document.createElement("p");
    detail.textContent = event.detail || event.text;
    card.append(label, detail);
    elements.research.append(card);
  }

  function showConfirmation(event) {
    if (state.cancelling || !state.running) {
      send({ type: "confirm_response", id: event.id, approved: false });
      return;
    }
    state.pendingConfirmation = event.id;
    elements.confirmReason.textContent = event.reason;
    elements.confirmAction.textContent = event.action;
    elements.humanRequired.hidden = !event.human_required;
    elements.dialog.showModal();
  }

  function closeConfirmation(approved) {
    if (!state.pendingConfirmation) return;
    send({ type: "confirm_response", id: state.pendingConfirmation, approved });
    state.pendingConfirmation = null;
    if (elements.dialog.open) elements.dialog.close();
  }

  function submit() {
    const text = elements.input.value.trim();
    if (!text || !state.connected || state.running) return;
    addMessage("user", text);
    state.currentAssistant = null;
    if (send({ type: "chat", text, role: "agent" })) {
      elements.input.value = "";
      resizeInput();
      setRunning(true);
    }
  }

  function resizeInput() {
    elements.input.style.height = "auto";
    elements.input.style.height = `${Math.min(elements.input.scrollHeight, 160)}px`;
  }

  function levelSelect(label, value, field) {
    const wrapper = document.createElement("label");
    wrapper.className = "level-field";
    const title = document.createElement("span");
    title.textContent = label;
    const select = document.createElement("select");
    select.dataset.field = field;
    ["off", "ask", "allow"].forEach((level) => {
      const option = document.createElement("option");
      option.value = level;
      option.textContent = level[0].toUpperCase() + level.slice(1);
      option.selected = level === value;
      select.append(option);
    });
    wrapper.append(title, select);
    return wrapper;
  }

  function addFolderRule(rule = { path: "", read: "allow", write: "ask", delete: "ask" }) {
    const node = elements.folderTemplate.content.firstElementChild.cloneNode(true);
    node.querySelector(".folder-path input").value = rule.path;
    const levels = node.querySelector(".folder-levels");
    levels.append(
      levelSelect("Read", rule.read, "read"),
      levelSelect("Write", rule.write, "write"),
      levelSelect("Delete", rule.delete, "delete"),
    );
    node.querySelector(".remove-folder").addEventListener("click", () => {
      if (elements.folders.children.length === 1) {
        setPermissionsStatus("At least one folder rule is required.", true);
        return;
      }
      node.remove();
    });
    elements.folders.append(node);
  }

  function renderPermissions(document) {
    state.permissions = document;
    elements.autoApprove.checked = document.auto_approve;
    elements.areas.textContent = "";
    const areaLabels = {
      terminal: "Terminal",
      git: "Git",
      web: "Web research",
      downloads: "Downloads",
    };
    Object.entries(areaLabels).forEach(([field, label]) => {
      elements.areas.append(levelSelect(label, document.areas[field], field));
    });
    elements.folders.textContent = "";
    document.folders.forEach(addFolderRule);
    elements.permissionsLoading.hidden = true;
    elements.permissionsContent.hidden = false;
    elements.savePermissions.disabled = false;
  }

  function collectPermissions() {
    const areas = {};
    elements.areas.querySelectorAll("select").forEach((select) => {
      areas[select.dataset.field] = select.value;
    });
    const folders = [...elements.folders.querySelectorAll(".folder-rule")].map((node) => ({
      path: node.querySelector(".folder-path input").value.trim(),
      read: node.querySelector('[data-field="read"]').value,
      write: node.querySelector('[data-field="write"]').value,
      delete: node.querySelector('[data-field="delete"]').value,
    }));
    return { auto_approve: elements.autoApprove.checked, areas, folders };
  }

  function setPermissionsStatus(message, error = false) {
    elements.permissionsStatus.textContent = message;
    elements.permissionsStatus.classList.toggle("error", error);
  }

  async function loadPermissions() {
    elements.permissionsLoading.hidden = false;
    elements.permissionsContent.hidden = true;
    elements.savePermissions.disabled = true;
    setPermissionsStatus("");
    const response = await fetch("/api/permissions", { cache: "no-store" });
    if (response.status === 401) {
      elements.permissionsDialog.close();
      await initialize();
      throw new Error("Forge is locked. Unlock it and try again.");
    }
    if (!response.ok) throw new Error(await response.text());
    renderPermissions(await response.json());
  }

  async function savePermissions() {
    elements.savePermissions.disabled = true;
    setPermissionsStatus("Saving and validating…");
    const response = await fetch("/api/permissions", {
      method: "PUT",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(collectPermissions()),
    });
    if (!response.ok) throw new Error(await response.text());
    renderPermissions(await response.json());
    setPermissionsStatus("Saved. New agent turns use these permissions.");
  }

  elements.composer.addEventListener("submit", (event) => {
    event.preventDefault();
    submit();
  });

  elements.input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      submit();
    }
  });
  elements.input.addEventListener("input", resizeInput);

  const takeover = document.querySelector("#takeover");
  const takeoverNote = document.querySelector("#takeover-note");
  takeover.addEventListener("click", () => {
    const on = takeover.getAttribute("aria-pressed") !== "true";
    takeover.setAttribute("aria-pressed", String(on));
    takeover.textContent = on ? "Give control back to Forge" : "Take over browser";
    takeoverNote.textContent = on
      ? "You are in control. Forge is paused and will re-read the page before acting."
      : "Forge is driving its own browser window.";
    send({ type: "takeover", on });
  });

  elements.cancel.addEventListener("click", () => {
    state.cancelling = true;
    send({ type: "cancel" });
    closeConfirmation(false);
  });

  elements.approve.addEventListener("click", (event) => {
    event.preventDefault();
    closeConfirmation(true);
  });
  elements.decline.addEventListener("click", (event) => {
    event.preventDefault();
    closeConfirmation(false);
  });
  elements.dialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    closeConfirmation(false);
  });

  document.querySelectorAll("[data-prompt]").forEach((button) => {
    button.addEventListener("click", () => {
      elements.input.value = button.dataset.prompt;
      resizeInput();
      elements.input.focus();
    });
  });

  document.querySelectorAll("[data-tab]").forEach((button) => {
    button.addEventListener("click", () => {
      document.querySelectorAll("[data-tab]").forEach((tab) => {
        const selected = tab === button;
        tab.classList.toggle("active", selected);
        tab.setAttribute("aria-selected", String(selected));
      });
      document.querySelectorAll(".panel").forEach((panel) => {
        const selected = panel.id === `panel-${button.dataset.tab}`;
        panel.classList.toggle("active", selected);
        panel.hidden = !selected;
      });
    });
  });

  elements.clearWork.addEventListener("click", () => {
    elements.terminal.textContent = "";
    elements.code.textContent = "";
    elements.research.textContent = "";
    state.counts = { terminal: 0, code: 0, research: 0 };
    Object.keys(state.counts).forEach((view) => {
      document.querySelector(`#${view}-count`).textContent = "0";
      document.querySelector(`#panel-${view} .empty-state`)?.removeAttribute("hidden");
    });
  });

  elements.loginForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    elements.loginError.hidden = true;
    try {
      await unlock(elements.loginToken.value);
    } catch (error) {
      elements.loginError.textContent = error.message;
      elements.loginError.hidden = false;
      elements.loginToken.select();
    }
  });
  elements.loginDialog.addEventListener("cancel", (event) => event.preventDefault());

  elements.openPermissions.addEventListener("click", async () => {
    elements.permissionsDialog.showModal();
    try {
      await loadPermissions();
    } catch (error) {
      setPermissionsStatus(error.message, true);
      elements.permissionsLoading.hidden = true;
    }
  });
  const closePermissions = () => {
    if (elements.permissionsDialog.open) elements.permissionsDialog.close();
  };
  elements.closePermissions.addEventListener("click", closePermissions);
  elements.cancelPermissions.addEventListener("click", closePermissions);
  elements.permissionsDialog.addEventListener("cancel", (event) => {
    event.preventDefault();
    closePermissions();
  });
  elements.addFolder.addEventListener("click", () => addFolderRule());
  elements.permissionsForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    try {
      await savePermissions();
    } catch (error) {
      setPermissionsStatus(error.message, true);
      elements.savePermissions.disabled = false;
    }
  });

  setConnection("connecting", "Connecting");
  initialize();
})();
