(() => {
  "use strict";

  const $ = (selector) => document.querySelector(selector);
  const $$ = (selector) => [...document.querySelectorAll(selector)];
  // All server and model text is inserted with textContent, never as HTML.
  const el = (tag, className = "", text = "") => {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text) node.textContent = text;
    return node;
  };

  const app = $("#app");
  const input = $("#input");
  const thread = $("#thread");
  const messages = $("#messages");

  const state = {
    socket: null,
    connected: false,
    running: false,
    cancelling: false,
    reconnectDelay: 800,
    reconnectTimer: null,
    projects: [],
    chats: [],
    chatId: null,
    projectId: null,
    assistant: null,
    approvals: new Map(),
    counts: { terminal: 0, code: 0, research: 0 },
    info: null,
    permissions: null,
    recorder: null,
    runChatId: null,
    parked: document.createElement("div"),
    editingProject: null,
    update: null,
  };

  // ------------------------------------------------------------ helpers

  let toastTimer = null;
  function toast(message) {
    const node = $("#toast");
    node.textContent = message;
    node.hidden = false;
    window.clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => (node.hidden = true), 4500);
  }

  async function api(path, options = {}) {
    const init = { cache: "no-store", ...options };
    if (init.json !== undefined) {
      init.body = JSON.stringify(init.json);
      init.headers = { "Content-Type": "application/json" };
    }
    const response = await fetch(path, init);
    if (response.status === 401 && path !== "/api/login") {
      initialize();
      throw new Error("Kuldur is locked. Unlock it and try again.");
    }
    if (!response.ok) throw new Error((await response.text()) || `request failed (${response.status})`);
    return response.status === 204 ? null : response.json();
  }

  const guard = (work) => async (...args) => {
    try {
      await work(...args);
    } catch (error) {
      toast(error.message);
    }
  };

  function scrollToEnd() {
    messages.scrollTop = messages.scrollHeight;
  }

  // ------------------------------------------------------------ markdown

  function inline(parent, text) {
    text.split(/(`[^`\n]+`|\*\*[^*\n]+\*\*)/).forEach((part) => {
      if (part.length > 2 && part.startsWith("`") && part.endsWith("`")) parent.append(el("code", "", part.slice(1, -1)));
      else if (part.length > 4 && part.startsWith("**") && part.endsWith("**")) parent.append(el("strong", "", part.slice(2, -2)));
      else if (part) parent.append(part);
    });
  }

  function copyButton(getText) {
    const button = el("button", "copy", "Copy");
    button.type = "button";
    button.addEventListener("click", guard(async () => {
      await navigator.clipboard.writeText(getText());
      button.textContent = "Copied";
      window.setTimeout(() => (button.textContent = "Copy"), 1500);
    }));
    return button;
  }

  function markdown(node, source) {
    node.textContent = "";
    source.split(/^```/m).forEach((block, index) => {
      if (index % 2) {
        const newline = block.indexOf("\n");
        const language = newline < 0 ? block : block.slice(0, newline);
        const code = newline < 0 ? "" : block.slice(newline + 1).replace(/\n$/, "");
        const box = el("div", "codeblock");
        const head = el("header");
        head.append(el("span", "", language.trim() || "code"), copyButton(() => code));
        box.append(head, el("pre", "", code));
        node.append(box);
        return;
      }
      let paragraph = [];
      let list = null;
      const flush = () => {
        if (!paragraph.length) return;
        const p = el("p");
        inline(p, paragraph.join("\n"));
        node.append(p);
        paragraph = [];
      };
      block.split("\n").forEach((line) => {
        const heading = line.match(/^#{1,4}\s+(.*)/);
        const bullet = line.match(/^\s*(?:[-*]|(\d+)\.)\s+(.*)/);
        if (bullet) {
          flush();
          const tag = bullet[1] ? "OL" : "UL";
          if (!list || list.tagName !== tag) {
            list = el(tag);
            if (bullet[1]) list.start = Number(bullet[1]);
            node.append(list);
          }
          const item = el("li");
          inline(item, bullet[2]);
          list.append(item);
          return;
        }
        list = null;
        if (heading) {
          flush();
          const h = el("h4");
          inline(h, heading[1]);
          node.append(h);
        } else if (!line.trim()) flush();
        else paragraph.push(line);
      });
      flush();
    });
  }

  // ------------------------------------------------------------ thread

  function welcome() {
    const box = el("div", "welcome");
    box.id = "welcome";
    const project = state.projects.find((p) => p.id === state.projectId);
    box.append(el("h1", "", project ? project.name : "What shall we work on?"), el("p", "", "Chat, code, or research. Everything runs on your machines."));
    const row = el("div", "suggestions");
    [
      ["Discuss an idea", "Give me three objections to my product idea."],
      ["Explore the workspace", "Inspect the workspace and summarize what is there."],
      ["Research the web", "Search the web for the latest stable Rust release and summarize it."],
      ["Write and run code", "Create a small hello.py script and run it."],
    ].forEach(([label, prompt]) => {
      const button = el("button", "ghost", label);
      button.type = "button";
      button.addEventListener("click", () => {
        input.value = prompt;
        resizeInput();
        input.focus();
      });
      row.append(button);
    });
    box.append(row);
    return box;
  }

  // A running turn belongs to one chat. While you look at another chat, its
  // messages collect in a hidden container and come back when you return.
  const away = () => state.running && state.chatId !== state.runChatId;
  const home = () => (away() ? state.parked : thread);
  function leaveRunChat() {
    if (state.running && state.chatId === state.runChatId) state.parked.replaceChildren(...thread.childNodes);
  }

  function addMessage(kind, text) {
    $("#welcome")?.remove();
    const node = el("div", `msg ${kind}`);
    if (kind === "assistant") {
      node.source = text;
      markdown(node, text);
    } else node.textContent = kind === "activity" ? toolLabel(text) : text;
    home().append(node);
    if (home() === thread) scrollToEnd();
    return node;
  }

  function toolLabel(name) {
    const labels = {
      run_command: "Ran a command", read_file: "Read a file", write_file: "Wrote a file",
      edit_file: "Edited a file", list_dir: "Listed a folder", delete_file: "Moved a file to the bin",
      browser_search: "Searched the web", browser_open: "Opened a page", browser_read: "Read the page",
      browser_click: "Clicked", browser_type: "Typed",
    };
    return labels[name] || name;
  }

  let renderPending = false;
  function appendToken(text) {
    if (!state.assistant) state.assistant = addMessage("assistant", "");
    const node = state.assistant;
    node.source += text;
    if (renderPending) return;
    renderPending = true;
    window.requestAnimationFrame(() => {
      renderPending = false;
      const atEnd = messages.scrollHeight - messages.scrollTop - messages.clientHeight < 80;
      markdown(node, node.source);
      if (atEnd) scrollToEnd();
    });
  }

  function showApproval(event) {
    if (state.cancelling || !state.running) {
      send({ type: "confirm_response", id: event.id, approved: false });
      return;
    }
    const card = el("div", "approval");
    card.append(el("h3", "", "Allow this action?"), el("p", "", event.reason), el("pre", "", event.action));
    if (event.human_required) card.append(el("p", "", "This one always needs you."));
    const actions = el("div", "actions");
    const decline = el("button", "ghost", "Decline");
    const approve = el("button", "primary-button", "Allow once");
    [decline, approve].forEach((button) => (button.type = "button"));
    decline.addEventListener("click", () => answer(event.id, false));
    approve.addEventListener("click", () => answer(event.id, true));
    actions.append(decline, approve);
    card.append(actions);
    state.approvals.set(event.id, card);
    home().append(card);
    if (home() !== thread) toast("Another chat is waiting for your approval. Open it to answer.");
    $("#run-label").textContent = "Waiting for your approval…";
    scrollToEnd();
  }

  function answer(id, approved) {
    const card = state.approvals.get(id);
    if (!card) return;
    state.approvals.delete(id);
    send({ type: "confirm_response", id, approved });
    card.querySelector(".actions").replaceWith(el("p", "", approved ? "Allowed." : "Declined."));
    $("#run-label").textContent = "Working…";
  }

  // ------------------------------------------------------------ activity panel

  function count(view) {
    state.counts[view] += 1;
    $(`#${view}-count`).textContent = String(state.counts[view]);
    $(`#panel-${view} .empty`).hidden = true;
  }

  function clearActivity() {
    ["terminal", "code", "research"].forEach((view) => {
      state.counts[view] = 0;
      $(`#${view}-count`).textContent = "";
      $(`#panel-${view} .empty`).hidden = false;
      $(`#${view}-output`).textContent = "";
    });
  }

  function addDiff(path, diff) {
    const card = el("details", "card-item");
    card.open = true;
    const pre = el("pre");
    (diff || "No textual difference.").split("\n").forEach((line) => {
      const kind = line.startsWith("+") ? "add" : line.startsWith("-") ? "del" : "";
      pre.append(el("span", kind, line), "\n");
    });
    card.append(el("summary", "", path), pre);
    $("#code-output").prepend(card);
  }

  function selectTab(name) {
    $$("#tabs button").forEach((tab) => tab.setAttribute("aria-selected", String(tab.dataset.tab === name)));
    ["terminal", "code", "research"].forEach((view) => ($(`#panel-${view}`).hidden = view !== name));
  }

  function openWork(open) {
    app.classList.toggle("work-open", open);
    $("#toggle-work").setAttribute("aria-pressed", String(open));
  }

  // ------------------------------------------------------------ socket

  function setConnection(kind, label) {
    $("#connection").dataset.state = kind;
    $("#connection-label").textContent = label;
    state.connected = kind === "connected";
    updateSend();
  }

  function updateSend() {
    const button = $("#send");
    button.classList.toggle("stop", state.running);
    button.setAttribute("aria-label", state.running ? "Interrupt" : "Send message");
    button.title = state.running ? "Interrupt (Esc)" : "Send (Enter)";
    button.disabled = !state.connected || (!state.running && !input.value.trim());
  }

  function setRunning(running) {
    state.running = running;
    if (!running) {
      if (state.parked.childNodes.length) toast("Kuldur finished in another chat.");
      state.parked.textContent = "";
      state.runChatId = null;
      state.cancelling = false;
      state.assistant = null;
      state.approvals.forEach((card) => card.querySelector(".actions")?.replaceWith(el("p", "", "Declined.")));
      state.approvals.clear();
    }
    $("#run-state").hidden = !running;
    $("#run-label").textContent = "Working…";
    updateSend();
    renderLibrary();
  }

  function send(payload) {
    if (state.socket?.readyState !== WebSocket.OPEN) return false;
    state.socket.send(JSON.stringify(payload));
    return true;
  }

  function handleEvent(event) {
    switch (event.type) {
      case "chat_token":
        appendToken(event.text);
        break;
      case "tool_call":
        state.assistant = null;
        addMessage("activity", event.name);
        $("#run-label").textContent = `${toolLabel(event.name)}…`;
        break;
      case "tool_result":
        if (event.text.startsWith("ERROR")) addMessage("error", event.text);
        break;
      case "terminal_output":
        $("#terminal-output").textContent += event.text;
        count("terminal");
        break;
      case "code_edit":
        addDiff(event.path, event.diff);
        count("code");
        break;
      case "research_step": {
        const card = el("article", "card-item");
        card.append(el("strong", "", event.action), el("p", "", event.detail || event.text));
        $("#research-output").append(card);
        count("research");
        if (state.counts.research === 1) {
          openWork(true);
          selectTab("research");
        }
        break;
      }
      case "confirm_request":
        showApproval(event);
        break;
      case "error":
        addMessage("error", event.message);
        break;
      case "step_limit":
        addMessage("error", `Kuldur stopped after ${event.steps} tool steps.`);
        break;
      case "done":
        if (event.reason === "cancelled") addMessage("activity", "Interrupted");
        setRunning(false);
        refreshLibrary();
        refreshUsage();
        break;
      default:
        break;
    }
  }

  function connect() {
    setConnection("connecting", "Connecting");
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(`${protocol}//${window.location.host}/ws`);
    state.socket = socket;
    socket.addEventListener("open", () => {
      state.reconnectDelay = 800;
      setConnection("connected", "Connected");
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
      retry();
    });
  }

  function retry() {
    window.clearTimeout(state.reconnectTimer);
    state.reconnectTimer = window.setTimeout(initialize, state.reconnectDelay);
    state.reconnectDelay = Math.min(state.reconnectDelay * 1.7, 8000);
  }

  async function initialize() {
    window.clearTimeout(state.reconnectTimer);
    try {
      const response = await fetch("/api/auth", { cache: "no-store" });
      if (!response.ok) throw new Error(`server returned ${response.status}`);
      const auth = await response.json();
      const login = $("#login-dialog");
      if (auth.required && !auth.authenticated) {
        setConnection("error", "Locked");
        if (!login.open) login.showModal();
        return;
      }
      if (login.open) login.close();
      if (!state.socket || state.socket.readyState >= WebSocket.CLOSING) connect();
      state.info = await api("/api/info");
      $("#model-name").textContent = state.info.model.split("/").pop();
      $("#model-name").title = state.info.model;
      await Promise.all([refreshLibrary(), refreshUsage(), refreshMode(), checkUpdate(true)]);
      api("/api/setup").then(({ status }) => {
        const missing = status.ollama_running === false || status.items.some((i) => !i.installed && i.downloadable);
        if (!missing) return;
        if (localStorage.getItem("kuldur-setup-seen")) toast("Some models are missing. Open Settings, then Setup.");
        else {
          localStorage.setItem("kuldur-setup-seen", "1");
          openSettings("setup");
        }
      }).catch(() => {});
    } catch (error) {
      setConnection("error", "Server unavailable");
      retry();
    }
  }

  // ------------------------------------------------------------ library

  function sideItem(label, active, onOpen, editLabel, onEdit) {
    const item = el("li", active ? "active" : "");
    const open = el("button", "open", label);
    open.type = "button";
    open.title = label;
    open.addEventListener("click", onOpen);
    item.append(open);
    if (onEdit) {
      const edit = el("button", "icon edit", "⋯");
      edit.type = "button";
      edit.title = editLabel;
      edit.setAttribute("aria-label", editLabel);
      edit.addEventListener("click", onEdit);
      item.append(edit);
    }
    return item;
  }

  function renderLibrary() {
    const projects = $("#project-list");
    projects.textContent = "";
    state.projects.forEach((project) => {
      projects.append(sideItem(project.name, project.id === state.projectId, () => selectProject(project.id), "Edit project", () => editProject(project)));
    });
    const chats = $("#chat-list");
    chats.textContent = "";
    const shown = state.chats.filter((c) => !state.projectId || c.project_id === state.projectId);
    shown.forEach((chat) => {
      const item = sideItem(chat.title, chat.id === state.chatId, () => openChat(chat.id));
      if (state.running && chat.id === state.runChatId) item.classList.add("running");
      chats.append(item);
    });
    const project = state.projects.find((p) => p.id === state.projectId);
    $("#chats-heading").textContent = project ? `Chats in ${project.name}` : "Recents";
    renderHeader();
  }

  function renderHeader() {
    const chat = state.chats.find((c) => c.id === state.chatId);
    $("#chat-title").textContent = chat ? chat.title : "New chat";
    $("#delete-chat").hidden = !chat;
    const projectId = chat ? chat.project_id : state.projectId;
    const project = state.projects.find((p) => p.id === projectId);
    $("#project-chip").hidden = !project;
    $("#project-chip").textContent = project ? project.name : "";
  }

  async function refreshLibrary() {
    try {
      const library = await api("/api/library");
      state.projects = library.projects;
      state.chats = library.chats;
      renderLibrary();
    } catch (error) {
      toast(error.message);
    }
  }

  function busy() {
    if (state.running) toast("Wait for Kuldur to finish, or press Esc to interrupt.");
    return state.running;
  }

  // Unsent text is kept per chat (and per project for a new chat), also across reloads.
  const draftKey = () => state.chatId || `new:${state.projectId || ""}`;
  function readDrafts() {
    try {
      return JSON.parse(localStorage.getItem("kuldur-drafts") || "{}");
    } catch {
      return {};
    }
  }
  function saveDraft() {
    const drafts = readDrafts();
    if (input.value) drafts[draftKey()] = input.value;
    else delete drafts[draftKey()];
    localStorage.setItem("kuldur-drafts", JSON.stringify(drafts));
  }
  function showDraft() {
    input.value = readDrafts()[draftKey()] || "";
    resizeInput();
  }

  function newChat() {
    saveDraft();
    leaveRunChat();
    state.chatId = null;
    if (!state.running) state.assistant = null;
    thread.textContent = "";
    thread.append(welcome());
    if (!state.running) clearActivity();
    renderLibrary();
    closeSidebarOnNarrow();
    showDraft();
    input.focus();
  }

  function selectProject(id) {
    state.projectId = state.projectId === id ? null : id;
    newChat();
  }

  const openChat = guard(async (id) => {
    if (id === state.chatId) return;
    const returning = state.running && id === state.runChatId;
    const chat = returning ? null : await api(`/api/chats/${id}`);
    saveDraft();
    leaveRunChat();
    state.chatId = id;
    if (!state.running) state.assistant = null;
    thread.textContent = "";
    if (!state.running) clearActivity();
    if (returning) thread.replaceChildren(...state.parked.childNodes);
    else {
      chat.transcript.forEach((entry) => addMessage(entry.kind, entry.text));
      if (!chat.transcript.length) thread.append(welcome());
    }
    renderLibrary();
    closeSidebarOnNarrow();
    showDraft();
    scrollToEnd();
  });

  const renameChat = guard(async () => {
    if (!state.chatId || busy()) return;
    const title = window.prompt("Rename chat", $("#chat-title").textContent);
    if (!title?.trim()) return;
    await api(`/api/chats/${state.chatId}`, { method: "PUT", json: { title } });
    await refreshLibrary();
  });

  const deleteChat = guard(async () => {
    if (!state.chatId || busy()) return;
    if (!window.confirm("Move this chat to the Recycle Bin?")) return;
    await api(`/api/chats/${state.chatId}`, { method: "DELETE" });
    newChat();
    await refreshLibrary();
  });

  function editProject(project) {
    state.editingProject = project?.id || null;
    $("#project-heading").textContent = project ? "Edit project" : "New project";
    $("#project-name").value = project?.name || "";
    $("#project-instructions").value = project?.instructions || "";
    $("#project-delete").hidden = !project;
    $("#project-dialog").showModal();
  }

  const saveProject = guard(async (event) => {
    event.preventDefault();
    const json = { name: $("#project-name").value, instructions: $("#project-instructions").value };
    let id = state.editingProject;
    if (id) await api(`/api/projects/${id}`, { method: "PUT", json });
    else {
      id = (await api("/api/projects", { method: "POST", json })).id;
      // Creation takes only a name; store the instructions with an update.
      await api(`/api/projects/${id}`, { method: "PUT", json });
    }
    $("#project-dialog").close();
    await refreshLibrary();
  });

  const deleteProject = guard(async () => {
    if (!window.confirm("Delete this project? Its chats are kept.")) return;
    await api(`/api/projects/${state.editingProject}`, { method: "DELETE" });
    if (state.projectId === state.editingProject) state.projectId = null;
    $("#project-dialog").close();
    await refreshLibrary();
  });

  // ------------------------------------------------------------ sending

  function resizeInput() {
    input.style.height = "auto";
    input.style.height = `${Math.min(input.scrollHeight, 200)}px`;
    updateSend();
  }

  let submitting = false;
  const submit = guard(async () => {
    const text = input.value.trim();
    if (state.running && text) {
      toast("Kuldur is busy with another message. Press Esc to interrupt it first.");
      return;
    }
    if (!text || !state.connected || submitting) return;
    submitting = true;
    try {
      if (!state.chatId) {
        const previous = draftKey();
        state.chatId = (await api("/api/chats", { method: "POST", json: { project_id: state.projectId } })).id;
        const drafts = readDrafts();
        delete drafts[previous];
        localStorage.setItem("kuldur-drafts", JSON.stringify(drafts));
      }
      state.assistant = null;
      if (send({ type: "chat", text, role: "agent", chat_id: state.chatId })) {
        state.runChatId = state.chatId;
        addMessage("user", text);
        input.value = "";
        saveDraft();
        setRunning(true);
        resizeInput();
        refreshLibrary();
      }
    } finally {
      submitting = false;
    }
  });

  function interrupt() {
    if (!state.running) return;
    state.cancelling = true;
    send({ type: "cancel" });
    [...state.approvals.keys()].forEach((id) => answer(id, false));
    $("#run-label").textContent = "Interrupting…";
  }

  // ------------------------------------------------------------ usage

  const gb = (bytes) => `${(bytes / 1024 ** 3).toFixed(1)} GB`;

  function meter(label, used, total) {
    const percent = total ? Math.min(100, (used / total) * 100) : 0;
    const box = el("span", percent > 90 ? "meter high" : "meter");
    const head = el("span", "meter-label");
    head.append(el("span", "", label), el("span", "", `${gb(used)} / ${gb(total)}`));
    const track = el("span", "meter-track");
    const fill = el("span", "meter-fill");
    fill.style.width = `${percent}%`;
    track.append(fill);
    box.append(head, track);
    return box;
  }

  async function refreshUsage() {
    let usage;
    try {
      usage = await api("/api/usage");
    } catch {
      return;
    }
    const ramName = usage.unified ? "Unified memory" : "RAM";
    const meters = () => {
      const list = [meter(ramName, usage.ram.used, usage.ram.total)];
      if (usage.vram) list.push(meter("VRAM", usage.vram.used, usage.vram.total));
      if (usage.disk) list.push(meter("SSD", usage.disk.used, usage.disk.total));
      return list;
    };
    $("#usage").replaceChildren(...meters());
    const detail = $("#usage-detail");
    detail.replaceChildren(...meters());
    if (state.info?.backend === "ollama") {
      if (!usage.models.length) detail.append(el("p", "note", "No model is loaded right now."));
      usage.models.forEach((model) => detail.append(el("p", "note", `Loaded: ${model.name}, ${gb(model.size)} (${gb(model.vram)} on the GPU)`)));
    }
  }

  // ------------------------------------------------------------ permissions

  function showMode(auto) {
    const button = $("#mode");
    button.textContent = auto ? "Auto-approve" : "Ask first";
    button.classList.toggle("auto", auto);
  }

  async function refreshMode() {
    state.permissions = await api("/api/permissions");
    showMode(state.permissions.auto_approve);
  }

  const toggleMode = guard(async () => {
    if (busy()) return;
    const current = await api("/api/permissions");
    const auto = !current.auto_approve;
    if (auto && !window.confirm("Auto-approve lets Kuldur do things that normally ask you. Web-tainted turns and hard denials still ask or stop. Turn it on?")) return;
    state.permissions = await api("/api/permissions", { method: "PUT", json: { ...current, auto_approve: auto } });
    showMode(state.permissions.auto_approve);
  });

  function levelSelect(label, value, field) {
    const wrapper = el("label", "level-field");
    const select = el("select");
    select.dataset.field = field;
    ["off", "ask", "allow"].forEach((level) => {
      const option = el("option", "", level[0].toUpperCase() + level.slice(1));
      option.value = level;
      option.selected = level === value;
      select.append(option);
    });
    wrapper.append(el("span", "", label), select);
    return wrapper;
  }

  function addFolder(rule = { path: "", read: "allow", write: "ask", delete: "ask" }) {
    const node = el("div", "folder-rule");
    const path = el("input", "path");
    path.type = "text";
    path.required = true;
    path.maxLength = 4096;
    path.value = rule.path;
    path.placeholder = "Folder path";
    path.setAttribute("aria-label", "Folder path");
    const remove = el("button", "remove-folder", "Remove");
    remove.type = "button";
    remove.addEventListener("click", () => {
      if ($$(".folder-rule").length === 1) toast("At least one folder rule is required.");
      else node.remove();
    });
    node.append(path, levelSelect("Read", rule.read, "read"), levelSelect("Write", rule.write, "write"), levelSelect("Delete", rule.delete, "delete"), remove);
    $("#folder-permissions").append(node);
  }

  function renderPermissions(document) {
    state.permissions = document;
    $("#auto-approve").checked = document.auto_approve;
    showMode(document.auto_approve);
    const labels = { terminal: "Terminal", git: "Git", web: "Web", downloads: "Downloads" };
    $("#area-permissions").replaceChildren(...Object.entries(labels).map(([field, label]) => levelSelect(label, document.areas[field], field)));
    $("#folder-permissions").textContent = "";
    document.folders.forEach(addFolder);
    $("#save-permissions").disabled = false;
  }

  function permissionsStatus(message, error = false) {
    $("#permissions-status").textContent = message;
    $("#permissions-status").classList.toggle("error", error);
  }

  async function savePermissions(event) {
    event.preventDefault();
    const areas = {};
    $$("#area-permissions select").forEach((s) => (areas[s.dataset.field] = s.value));
    const folders = $$(".folder-rule").map((node) => ({
      path: node.querySelector(".path").value.trim(),
      read: node.querySelector('[data-field="read"]').value,
      write: node.querySelector('[data-field="write"]').value,
      delete: node.querySelector('[data-field="delete"]').value,
    }));
    try {
      renderPermissions(await api("/api/permissions", { method: "PUT", json: { auto_approve: $("#auto-approve").checked, areas, folders } }));
      permissionsStatus("Saved.");
    } catch (error) {
      permissionsStatus(error.message, true);
    }
  }

  // ------------------------------------------------------------ settings

  async function checkUpdate(quiet = false) {
    const status = $("#update-status");
    if (!quiet) status.textContent = "Checking for updates…";
    try {
      const update = await api("/api/update");
      state.update = update;
      $("#update-info").replaceChildren(
        el("dt", "", "Installed"), el("dd", "", `Version ${update.current}`),
        el("dt", "", "Latest"), el("dd", "", `Version ${update.latest}`),
        el("dt", "", "Platform"), el("dd", "", update.asset_name || "Not supported"),
      );
      $("#download-page").href = update.downloads_url;
      $("#install-update").hidden = !update.available;
      $("#update-notice").hidden = !update.available;
      $("#update-notice-label").textContent = update.available ? `Update ${update.latest}` : "Up to date";
      status.textContent = update.available ? `Kuldur ${update.latest} is ready.` : "Kuldur is up to date.";
    } catch (error) {
      if (!quiet) status.textContent = error.message;
    }
  }

  const installUpdate = guard(async () => {
    const button = $("#install-update");
    button.disabled = true;
    button.textContent = "Downloading…";
    $("#update-status").textContent = "Downloading and verifying the update…";
    try {
      await api("/api/update", { method: "POST" });
      $("#update-status").textContent = "Update verified. Restarting Kuldur…";
      button.textContent = "Restarting…";
    } catch (error) {
      button.disabled = false;
      button.textContent = "Update and restart";
      throw error;
    }
  });

  const openSettings = guard(async (page = "general") => {
    $$("[data-view]").forEach((view) => (view.hidden = view.dataset.view !== page));
    $$("[data-page]").forEach((button) => button.classList.toggle("active", button.dataset.page === page));
    if (!$("#settings").open) $("#settings").showModal();
    if (page === "permissions") {
      permissionsStatus("");
      renderPermissions(await api("/api/permissions"));
    } else if (page === "setup") await renderSetup();
    else if (page === "usage") await refreshUsage();
    else if (page === "updates") await checkUpdate();
    else if (page === "model") {
      state.info = await api("/api/info");
      const rows = [
        ["Model", state.info.model], ["Server", `${state.info.backend} at ${state.info.host}`],
        ["Context", `${state.info.context_tokens} tokens`], ["Step limit", String(state.info.max_steps)],
        ["Command timeout", `${state.info.command_timeout} s`], ["Workspace", state.info.workspace],
        ["Dictation", state.info.voice ? "Ready (runs on this machine)" : "Not set up: tools/whisper needs whisper-cli and ggml-base.bin"],
        ["Kuldur", state.info.version],
      ];
      $("#model-info").replaceChildren(...rows.flatMap(([k, v]) => [el("dt", "", k), el("dd", "", v)]));
    }
  });

  let setupTimer = null;
  async function renderSetup() {
    window.clearTimeout(setupTimer);
    const { status, job } = await api("/api/setup");
    const list = $("#setup-list");
    list.textContent = "";
    if (status.ollama_running === false) {
      const box = el("div", "row");
      box.append(el("span", "error-text", "Ollama is not running. Kuldur needs it to run the models."));
      const link = el("a", "primary-button", "Get Ollama");
      link.href = "https://ollama.com/download";
      link.target = "_blank";
      link.rel = "noopener noreferrer";
      const again = el("button", "ghost", "Check again");
      again.type = "button";
      again.addEventListener("click", guard(renderSetup));
      box.append(link, again);
      list.append(box);
    }
    const running = job && !job.done;
    status.items.forEach((item) => {
      const row = el("div", "row");
      const info = el("div");
      info.append(el("strong", "", item.label), el("div", "note", `${item.size}. ${item.note}`));
      row.append(info);
      if (item.installed) row.append(el("span", "note", "Installed"));
      else if (running && job.id === item.id) row.append(el("span", "note", `${job.status} ${Math.round(job.percent)}%`));
      else if (item.downloadable) {
        const button = el("button", "primary-button", "Download");
        button.type = "button";
        button.disabled = Boolean(running);
        button.addEventListener("click", guard(async () => {
          await api(`/api/setup/${item.id}`, { method: "POST" });
          await renderSetup();
        }));
        row.append(button);
      } else row.append(el("span", "note", "Missing"));
      list.append(row);
    });
    if (job?.error) list.append(el("p", "error-text", job.error));
    if (running) setupTimer = window.setTimeout(guard(renderSetup), 1000);
  }

  function applyTheme(choice) {
    const dark = choice === "dark" || (choice === "system" && window.matchMedia("(prefers-color-scheme: dark)").matches);
    document.documentElement.dataset.theme = dark ? "dark" : "light";
  }

  const narrow = () => window.matchMedia("(max-width: 800px)").matches;
  function closeSidebarOnNarrow() {
    if (narrow()) app.classList.add("no-sidebar");
  }

  // ------------------------------------------------------------ dictation

  function wavFrom(samples, rate) {
    const view = new DataView(new ArrayBuffer(44 + samples.length * 2));
    const text = (offset, value) => [...value].forEach((c, i) => view.setUint8(offset + i, c.charCodeAt(0)));
    text(0, "RIFF");
    view.setUint32(4, 36 + samples.length * 2, true);
    text(8, "WAVE");
    text(12, "fmt ");
    view.setUint32(16, 16, true);
    view.setUint16(20, 1, true);
    view.setUint16(22, 1, true);
    view.setUint32(24, rate, true);
    view.setUint32(28, rate * 2, true);
    view.setUint16(32, 2, true);
    view.setUint16(34, 16, true);
    text(36, "data");
    view.setUint32(40, samples.length * 2, true);
    samples.forEach((s, i) => view.setInt16(44 + i * 2, Math.max(-1, Math.min(1, s)) * 0x7fff, true));
    return new Blob([view], { type: "audio/wav" });
  }

  // whisper.cpp wants 16 kHz mono PCM.
  async function toWav(blob) {
    const context = new AudioContext();
    try {
      const decoded = await context.decodeAudioData(await blob.arrayBuffer());
      const offline = new OfflineAudioContext(1, Math.ceil(decoded.duration * 16000), 16000);
      const source = offline.createBufferSource();
      source.buffer = decoded;
      source.connect(offline.destination);
      source.start();
      return wavFrom((await offline.startRendering()).getChannelData(0), 16000);
    } finally {
      await context.close();
    }
  }

  const transcribe = guard(async (blob) => {
    const mic = $("#mic");
    mic.disabled = true;
    input.placeholder = "Transcribing…";
    try {
      const response = await fetch("/api/transcribe", { method: "POST", headers: { "Content-Type": "audio/wav" }, body: await toWav(blob) });
      if (!response.ok) throw new Error(await response.text());
      const { text } = await response.json();
      if (!text) toast("No speech was heard.");
      else {
        input.value = input.value ? `${input.value.trimEnd()} ${text}` : text;
        resizeInput();
        input.focus();
      }
    } finally {
      mic.disabled = false;
      input.placeholder = "How can I help you today?";
    }
  });

  function stopRecording(discard = false) {
    const recording = state.recorder;
    if (!recording) return;
    recording.discard = discard;
    recording.recorder.stop();
  }

  const toggleRecording = guard(async () => {
    if (state.recorder) return stopRecording();
    state.info = await api("/api/info");
    if (!state.info.voice) return openSettings("model");
    if (!navigator.mediaDevices?.getUserMedia) return toast("The microphone needs http://127.0.0.1 or https.");
    const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
    const recorder = new MediaRecorder(stream);
    const chunks = [];
    const recording = { recorder, discard: false, limit: null };
    state.recorder = recording;
    recorder.addEventListener("dataavailable", (event) => chunks.push(event.data));
    recorder.addEventListener("stop", () => {
      window.clearTimeout(recording.limit);
      stream.getTracks().forEach((track) => track.stop());
      state.recorder = null;
      $("#mic").classList.remove("recording");
      $("#mic").title = "Dictate";
      input.placeholder = "How can I help you today?";
      if (!recording.discard) transcribe(new Blob(chunks, { type: recorder.mimeType }));
    });
    recorder.start();
    recording.limit = window.setTimeout(() => stopRecording(), 5 * 60 * 1000);
    $("#mic").classList.add("recording");
    $("#mic").title = "Stop recording";
    input.placeholder = "Listening… click the microphone to finish, Esc to discard";
  });

  // ------------------------------------------------------------ wiring

  $("#composer").addEventListener("submit", (event) => {
    event.preventDefault();
    if (state.running) interrupt();
    else submit();
  });
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
      event.preventDefault();
      submit();
    }
  });
  input.addEventListener("input", () => {
    resizeInput();
    saveDraft();
  });
  document.addEventListener("keydown", (event) => {
    if (event.key !== "Escape" || $$("dialog").some((d) => d.open)) return;
    if (state.recorder) stopRecording(true);
    else interrupt();
  });

  $("#new-chat").addEventListener("click", newChat);
  $("#new-project").addEventListener("click", () => editProject(null));
  $("#project-form").addEventListener("submit", saveProject);
  $("#project-cancel").addEventListener("click", () => $("#project-dialog").close());
  $("#project-delete").addEventListener("click", deleteProject);
  $("#chat-title").addEventListener("click", renameChat);
  $("#delete-chat").addEventListener("click", deleteChat);
  $("#toggle-work").addEventListener("click", () => openWork(!app.classList.contains("work-open")));
  $$("#tabs button").forEach((tab) => tab.addEventListener("click", () => selectTab(tab.dataset.tab)));
  $("#hide-sidebar").addEventListener("click", () => app.classList.add("no-sidebar"));
  $("#show-sidebar").addEventListener("click", () => app.classList.remove("no-sidebar"));
  $("#mic").addEventListener("click", toggleRecording);
  $("#mode").addEventListener("click", toggleMode);

  $("#open-settings").addEventListener("click", () => openSettings("general"));
  $("#usage").addEventListener("click", () => openSettings("usage"));
  $("#update-notice").addEventListener("click", () => openSettings("updates"));
  $("#close-settings").addEventListener("click", () => $("#settings").close());
  $$("[data-page]").forEach((button) => button.addEventListener("click", () => openSettings(button.dataset.page)));
  $("#add-folder").addEventListener("click", () => addFolder());
  $("#permissions-form").addEventListener("submit", savePermissions);
  $("#check-update").addEventListener("click", () => checkUpdate());
  $("#install-update").addEventListener("click", installUpdate);

  const takeover = $("#takeover");
  takeover.addEventListener("click", () => {
    const on = takeover.getAttribute("aria-pressed") !== "true";
    if (!send({ type: "takeover", on })) return;
    takeover.setAttribute("aria-pressed", String(on));
    takeover.textContent = on ? "Give control back" : "Take over browser";
    $("#takeover-note").textContent = on ? "You are in control. Kuldur is paused." : "Kuldur drives its own browser window.";
  });

  const theme = $("#theme");
  theme.value = localStorage.getItem("kuldur-theme") || "system";
  applyTheme(theme.value);
  theme.addEventListener("change", () => {
    localStorage.setItem("kuldur-theme", theme.value);
    applyTheme(theme.value);
  });
  window.matchMedia("(prefers-color-scheme: dark)").addEventListener("change", () => applyTheme(theme.value));

  $("#login-form").addEventListener("submit", async (event) => {
    event.preventDefault();
    $("#login-error").hidden = true;
    try {
      await api("/api/login", { method: "POST", json: { token: $("#login-token").value } });
      $("#login-token").value = "";
      $("#login-dialog").close();
      await initialize();
    } catch (error) {
      $("#login-error").textContent = error.message;
      $("#login-error").hidden = false;
    }
  });
  $("#login-dialog").addEventListener("cancel", (event) => event.preventDefault());

  window.setInterval(() => {
    if (!document.hidden && state.connected) refreshUsage();
  }, 5000);

  closeSidebarOnNarrow();
  thread.append(welcome());
  updateSend();
  initialize();
})();
