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
    if (kind === "assistant" || kind === "update") {
      node.source = text;
      markdown(node, text);
    } else if (kind === "user") showUserText(node, text);
    else node.textContent = kind === "activity" ? toolLabel(text) : text;
    home().append(node);
    if (home() === thread) scrollToEnd();
    return node;
  }

  // System notices, for the owner who is doing something else meanwhile.
  // Kuldur's own Mac window shows them through the app.
  const appNotice = window.webkit?.messageHandlers?.notice;

  function allowNotices() {
    if ("Notification" in window && Notification.permission === "default") Notification.requestPermission();
  }

  function notice(title, body) {
    if (appNotice && !document.hasFocus()) return appNotice.postMessage(`${title}\n${body.slice(0, 240)}`);
    if (document.hasFocus() || !("Notification" in window) || Notification.permission !== "granted") return;
    const note = new Notification(title, { body: body.slice(0, 240), tag: "kuldur" });
    note.addEventListener("click", () => {
      window.focus();
      note.close();
    });
  }

  function toolLabel(name) {
    const labels = {
      run_command: "Ran a command", read_file: "Read a file", write_file: "Wrote a file",
      edit_file: "Edited a file", list_dir: "Listed a folder", delete_file: "Moved a file to the bin",
      browser_search: "Searched the web", browser_open: "Read a page", browser_act: "Used a page",
      browser_look: "Looked at the page", browser_video: "Used a video",
      desktop_look: "Looked at your desktop", desktop_act: "Used your desktop",
      read_document: "Read a document", look_at_image: "Looked at a picture", watch_media: "Watched or listened to a file",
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
    if (event.for_job) {
      const always = el("button", "ghost", "Allow file changes for this job");
      always.type = "button";
      always.title = "Kuldur has read web pages, which could try to mislead it. It may then write files in the folders you allowed without asking, until this job ends. Commands and deleting still ask.";
      always.addEventListener("click", () => answer(event.id, true, true));
      actions.insertBefore(always, approve);
    }
    notice("Kuldur needs your OK", event.action);
    state.approvals.set(event.id, card);
    home().append(card);
    if (home() !== thread) toast("Another chat is waiting for your approval. Open it to answer.");
    $("#run-label").textContent = "Waiting for your approval…";
    scrollToEnd();
  }

  function answer(id, approved, forJob = false) {
    const card = state.approvals.get(id);
    if (!card) return;
    state.approvals.delete(id);
    send({ type: "confirm_response", id, approved, for_job: forJob });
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
    ["terminal", "code", "research", "watch"].forEach((view) => ($(`#panel-${view}`).hidden = view !== name));
    if (name === "watch") listWindows();
    if (name === "research") {
      syncBrowser();
      paintFrame();
    }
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
    button.disabled = !state.connected || (!state.running && !input.value.trim() && !attached().length);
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
    if (!running) $("#desktop-bar").hidden = true;
    $("#run-state").hidden = !running;
    $("#run-label").textContent = "Working…";
    updateSend();
    renderLibrary();
  }

  // Stays up until the job ends, also between two actions.
  function showDesktop({ state: what, program }) {
    if (!state.running || state.cancelling) return;
    const bar = $("#desktop-bar");
    const labels = {
      looking: `Kuldur is using your desktop: looking at ${program}`,
      using: `Kuldur is using your desktop: working in ${program}`,
      paused: `Paused while you use the computer. Kuldur goes on in ${program} after 3 quiet seconds.`,
    };
    bar.dataset.state = what;
    $("#desktop-label").textContent = labels[what] || "Kuldur is using your desktop";
    bar.hidden = false;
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
        // The access card already says it.
        if (event.text.includes("path is outside the allowed directories")) break;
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
      case "desktop":
        showDesktop(event);
        break;
      case "update": {
        state.assistant = null;
        const text = `Update after ${event.minutes} min\n\n${event.text}`;
        addMessage("update", text);
        notice("Kuldur: update", event.text);
        break;
      }
      case "job_running":
        rejoin(event.chat_id);
        break;
      case "access_blocked":
        showAccess(event);
        break;
      case "confirm_request":
        showApproval(event);
        break;
      case "model_choice":
        addMessage("activity", `${event.tier} model: ${event.model.split("/").pop()}`);
        break;
      case "error":
        addMessage("error", event.message);
        break;
      case "step_limit":
        addMessage("error", `Kuldur stopped after ${event.steps} tool steps.`);
        break;
      case "done":
        if (event.reason === "cancelled") addMessage("activity", "Interrupted");
        else {
          readAloud(state.assistant?.source);
          notice("Kuldur is done", state.assistant?.source || "");
        }
        setRunning(false);
        refreshLibrary();
        refreshUsage();
        break;
      default:
        break;
    }
  }

  // A long job went on while this page was closed or disconnected.
  async function rejoin(chatId) {
    state.runChatId = chatId;
    state.assistant = null;
    setRunning(true);
    $("#run-label").textContent = "Still working on your job…";
    if (!chatId || (state.chatId && state.chatId !== chatId)) return;
    try {
      const chat = await api(`/api/chats/${chatId}`);
      state.chatId = chatId;
      const cards = [...state.approvals.values()];
      thread.textContent = "";
      chat.transcript.forEach((entry) => addMessage(entry.kind, entry.text));
      cards.forEach((card) => thread.append(card));
      renderLibrary();
      scrollToEnd();
    } catch (error) {
      toast(error.message);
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
      if (state.info.backend === "ollama") {
        $("#model-pick").hidden = false;
        $("#model-name").hidden = true;
        $("#model-pick").value = localStorage.getItem("kuldur-model-pick") || "auto";
      }
      await Promise.all([refreshLibrary(), refreshUsage(), refreshMode(), checkUpdate(true), syncBrowser()]);
      api("/api/setup").then(({ status }) => {
        const missing = status.ollama_running === false || status.items.some((i) => !i.installed && i.downloadable && !i.optional);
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
    renderAttachments();
    resizeInput();
  }

  // ------------------------------------------------------------ attachments

  // Files wait here, per chat like the drafts, and are uploaded on send.
  const waiting = new Map();
  const attached = () => waiting.get(draftKey()) || [];
  const MAX_FILES = 20;
  const MAX_FILE_BYTES = 1024 ** 3;
  // Kept in step with ATTACHED in src/store.rs.
  const ATTACHED = "\n\nRead the attached files (use read_document, look_at_image or watch_media):";

  function fileSize(bytes) {
    if (bytes < 1024) return `${bytes} B`;
    if (bytes < 1024 ** 2) return `${Math.round(bytes / 1024)} KB`;
    return `${(bytes / 1024 ** 2).toFixed(1)} MB`;
  }

  function fileChip(name, detail, onRemove) {
    const chip = el("span", "file-chip");
    chip.title = name;
    chip.append(el("span", "name", name));
    if (detail) chip.append(el("span", "size", detail));
    if (onRemove) {
      const remove = el("button", "", "×");
      remove.type = "button";
      remove.setAttribute("aria-label", `Remove ${name}`);
      remove.addEventListener("click", onRemove);
      chip.append(remove);
    }
    return chip;
  }

  function renderAttachments() {
    const box = $("#attachments");
    const items = attached();
    box.hidden = !items.length;
    box.replaceChildren(...items.map((item) => {
      const chip = fileChip(item.file.name, item.busy ? "Uploading…" : fileSize(item.file.size), item.busy ? null : () => {
        waiting.set(draftKey(), attached().filter((other) => other !== item));
        renderAttachments();
        input.focus();
      });
      if (item.failed) chip.classList.add("failed");
      return chip;
    }));
    updateSend();
  }

  function addFiles(files) {
    const items = [...attached()];
    for (const file of files) {
      if (items.length >= MAX_FILES) {
        toast(`You can attach up to ${MAX_FILES} files to one message.`);
        break;
      }
      if (file.size > MAX_FILE_BYTES) toast(`${file.name} is too big. The limit is 1 GB.`);
      else items.push({ file, path: null, busy: false, failed: false });
    }
    waiting.set(draftKey(), items);
    renderAttachments();
    input.focus();
  }

  // A failed upload keeps its chip; files already uploaded are not sent twice.
  async function uploadFiles(items, chatId) {
    for (const item of items.filter((i) => !i.path)) {
      item.busy = true;
      item.failed = false;
      renderAttachments();
      try {
        const saved = await api(`/api/chats/${chatId}/files`, {
          method: "POST",
          headers: { "Content-Type": "application/octet-stream", "X-File-Name": encodeURIComponent(item.file.name) },
          body: item.file,
        });
        item.path = saved.path;
      } catch (error) {
        item.failed = true;
        throw new Error(`Could not attach ${item.file.name}: ${error.message}`);
      } finally {
        item.busy = false;
        renderAttachments();
      }
    }
    return items.map((item) => item.path);
  }

  function showUserText(node, text) {
    const at = text.lastIndexOf(ATTACHED);
    if (at < 0) {
      node.textContent = text;
      return;
    }
    node.textContent = text.slice(0, at);
    const chips = el("div", "attachments");
    text.slice(at + ATTACHED.length).split("\n").filter((line) => line.startsWith("- ")).forEach((line) => {
      chips.append(fileChip(line.slice(2).split("/").pop()));
    });
    node.append(chips);
  }

  const hasFiles = (event) => [...(event.dataTransfer?.types || [])].includes("Files");
  let dragDepth = 0;
  function dragging(change) {
    dragDepth = change ? Math.max(0, dragDepth + change) : 0;
    $("#chat").classList.toggle("dropping", dragDepth > 0);
  }
  $("#attach").addEventListener("click", () => $("#attach-input").click());
  $("#attach-input").addEventListener("change", (event) => {
    addFiles([...event.target.files]);
    event.target.value = "";
  });
  $("#chat").addEventListener("dragenter", (event) => hasFiles(event) && dragging(1));
  $("#chat").addEventListener("dragleave", (event) => hasFiles(event) && dragging(-1));
  $("#chat").addEventListener("drop", (event) => {
    if (!hasFiles(event)) return;
    const items = [...event.dataTransfer.items].filter((item) => item.kind === "file");
    const files = items.filter((item) => !item.webkitGetAsEntry?.()?.isDirectory).map((item) => item.getAsFile()).filter(Boolean);
    if (files.length < items.length) toast("Folders cannot be attached. Drop the files inside instead.");
    addFiles(files);
  });
  // Without this a file dropped beside the chat would replace the whole page.
  window.addEventListener("dragover", (event) => hasFiles(event) && event.preventDefault());
  window.addEventListener("drop", (event) => {
    if (hasFiles(event)) event.preventDefault();
    dragging(0);
  });
  input.addEventListener("paste", (event) => {
    const files = [...(event.clipboardData?.files || [])];
    // Copied cells and text can carry a picture too; then the text is wanted.
    if (!files.length || event.clipboardData.types.includes("text/plain")) return;
    event.preventDefault();
    addFiles(files);
  });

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
  // `spoken` is a hands-free sentence; the draft in the box stays as it is.
  const submit = guard(async (spoken = "") => {
    const words = spoken || input.value.trim();
    const items = spoken ? [] : attached();
    if (state.running && (words || items.length)) {
      toast("Kuldur is busy with another message. Press Esc to interrupt it first.");
      return;
    }
    if ((!words && !items.length) || !state.connected || submitting) return;
    submitting = true;
    try {
      if (!state.chatId) {
        const previous = draftKey();
        state.chatId = (await api("/api/chats", { method: "POST", json: { project_id: state.projectId } })).id;
        const drafts = readDrafts();
        delete drafts[previous];
        localStorage.setItem("kuldur-drafts", JSON.stringify(drafts));
        saveDraft();
        const files = waiting.get(previous) || [];
        waiting.delete(previous);
        waiting.set(state.chatId, files);
      }
      const chatId = state.chatId;
      let text = words;
      if (items.length) {
        const paths = await uploadFiles(items, chatId);
        if (state.chatId !== chatId) throw new Error("The files are attached in the other chat. Go back there and press send.");
        text = `${words || `What is in ${items.map((item) => item.file.name).join(", ")}?`}${ATTACHED}\n${paths.map((path) => `- ${path}`).join("\n")}`;
      }
      state.assistant = null;
      if (send({ type: "chat", text, role: "agent", chat_id: state.chatId, model: $("#model-pick").hidden ? undefined : $("#model-pick").value, live: watching.on && $("#watch-share").checked, keep_working: $("#work-pick").value !== "", update_minutes: Number($("#work-pick").value) || 0 })) {
        hush();
        state.runChatId = state.chatId;
        addMessage("user", text);
        if ($("#work-pick").value !== "") allowNotices();
        $("#work-pick").value = "";
        if (!spoken) {
          input.value = "";
          saveDraft();
          waiting.delete(state.chatId);
          renderAttachments();
        }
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
    $("#desktop-label").textContent = "Stopping…";
  }

  $("#desktop-stop").addEventListener("click", interrupt);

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

  const ACCESS = [
    ["own", "Kuldur's folder", "Only its own workspace."],
    ["usual", "My usual folders", "Desktop, Documents, Downloads, Pictures, Music and videos."],
    ["full", "Full computer", "Every folder and drive, plus terminal, git, web and downloads. Risky commands still ask."],
  ];

  function accessLevel(document) {
    const open = document.folders.filter((f) => f.write !== "off").map((f) => f.path);
    if (open.some((path) => /^(\/|[a-z]:\\?)$/i.test(path))) return "full";
    const usual = state.info?.usual_folders || [];
    if (usual.length && usual.every((path) => open.includes(path))) return "usual";
    return usual.some((path) => open.includes(path)) ? "" : "own";
  }

  async function giveAccess(request) {
    if (request.level === "full" && !window.confirm("Give Kuldur full access? It can then read and change files anywhere on this computer and run ordinary commands without asking. Deleting and risky commands still ask, and saved passwords and keys stay closed.")) return false;
    const saved = await api("/api/access", { method: "PUT", json: request });
    renderPermissions(saved);
    return true;
  }

  function renderAccess(document) {
    const current = accessLevel(document);
    $("#access-levels").replaceChildren(...ACCESS.map(([level, label, detail]) => {
      const button = el("button", "access-level");
      button.type = "button";
      button.setAttribute("aria-pressed", String(level === current));
      button.append(el("strong", "", label), el("span", "", detail));
      button.addEventListener("click", async () => {
        try {
          if (await giveAccess({ level })) permissionsStatus("Saved.");
        } catch (error) {
          permissionsStatus(error.message, true);
        }
      });
      return button;
    }));
  }

  // Shown in the chat when a file was refused. Works once the job has ended,
  // because permissions never change in the middle of one.
  function showAccess(event) {
    if ($(".access-card:not(.answered)")) return;
    const card = el("article", "approval access-card");
    card.append(el("strong", "", "Kuldur can't open this place"), el("p", "", event.path));
    const row = el("div", "actions");
    const choices = [["full", "Full computer"], ["usual", "My usual folders"]];
    if (event.folder) choices.unshift(["folder", `Allow ${event.folder.split(/[\\/]/).filter(Boolean).pop()}`]);
    choices.forEach(([level, label], index) => {
      const button = el("button", index ? "ghost" : "primary-button", label);
      button.type = "button";
      if (level === "folder") button.title = event.folder;
      button.addEventListener("click", async () => {
        if (busy()) return;
        try {
          if (!(await giveAccess(level === "folder" ? { level, path: event.folder } : { level }))) return;
          card.classList.add("answered");
          row.replaceChildren(el("span", "", `Allowed: ${label.replace(/^Allow /, "")}`));
          submit("You now have access to that place. Please continue with what I asked.");
        } catch (error) {
          toast(error.message);
        }
      });
      row.append(button);
    });
    card.append(row);
    home().append(card);
    scrollToEnd();
  }

  function renderPermissions(document) {
    renderAccess(document);
    state.permissions = document;
    $("#auto-approve").checked = document.auto_approve;
    showMode(document.auto_approve);
    const labels = { terminal: "Terminal", git: "Git", web: "Web", downloads: "Downloads", desktop: "Desktop" };
    $("#area-permissions").replaceChildren(...Object.entries(labels).map(([field, label]) => levelSelect(label, document.areas[field], field)));
    if (state.info?.desktop === false) {
      $('#area-permissions [data-field="desktop"]').disabled = true;
      $("#desktop-note").textContent = "Desktop control is not available on this system yet, only on Windows and macOS.";
    }
    $("#desktop-missing").textContent = state.info?.desktop_missing || "";
    $("#desktop-missing").hidden = !state.info?.desktop_missing;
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
      state.info = await api("/api/info"); // macOS permissions change while Kuldur runs
      renderPermissions(await api("/api/permissions"));
    } else if (page === "models") await renderModels();
    else if (page === "setup") await renderSetup();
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

  $("#model-pick").addEventListener("change", guard(async () => {
    const mode = $("#model-pick").value;
    localStorage.setItem("kuldur-model-pick", mode);
    const { prefs } = await api("/api/models");
    await api("/api/models", { method: "PUT", json: { ...prefs, mode } });
  }));

  // ------------------------------------------------- models and memory
  let modelsTimer = null;
  const gigabytes = (bytes) => (bytes / 1073741824).toFixed(1);
  const megabytes = (bytes) => Math.round(bytes / 1048576);
  const FIT = {
    fast: "Runs fast on this machine",
    slow: "Runs, but slowly (uses system memory)",
    too_big: "Too big for this machine",
  };
  const TIERS = [
    ["fast", "Fast", "simple questions and chat"],
    ["balanced", "Balanced", "everyday tasks and tools"],
    ["deep", "Deep", "hard coding and long jobs"],
  ];

  function button(label, className, onClick) {
    const b = el("button", className, label);
    b.type = "button";
    b.addEventListener("click", guard(onClick));
    return b;
  }

  async function renderModels() {
    window.clearTimeout(modelsTimer);
    const data = await api("/api/models");
    const body = $("#models-body");
    body.textContent = "";
    if (data.backend !== "ollama") {
      body.append(el("p", "note", "Models are managed by the llama.cpp server here. Change them where that server is started."));
    } else {
      renderModelChoices(body, data);
    }
    await renderMemory(body, data.backend === "ollama");
  }

  function renderModelChoices(body, data) {
    if (data.ollama_running === false) {
      const box = el("div", "row");
      box.append(el("span", "error-text", "Ollama is not running."), button("Check again", "ghost", renderModels));
      body.append(box);
    }
    const { machine } = data;
    const graphics = machine.vram ? `, ${gigabytes(machine.vram)} GB graphics memory` : machine.unified ? " (shared with graphics)" : "";
    body.append(el("p", "note", `This machine: ${gigabytes(machine.ram)} GB memory${graphics}.`));
    const job = data.job;
    const running = Boolean(job && !job.done);
    const status = el("p", running ? "note" : job?.error ? "error-text" : "note");
    status.id = "model-job";
    status.textContent = running ? `Downloading ${job.id.replace(/^model:/, "")}: ${job.status} ${Math.round(job.percent)}%` : job?.error || "";
    body.append(status);

    body.append(el("h4", "", "Which model answers"));
    body.append(el("p", "note", "Auto sends simple questions to the Fast model, tool and file jobs to Balanced, and coding to Deep. If a model is not installed, the nearest installed one answers. You can also pin one in the box next to the send button."));
    const form = el("form");
    const names = new Set([...data.installed, data.prefs.fast, data.prefs.balanced, data.prefs.deep]);
    TIERS.forEach(([tier, label, hint]) => {
      const row = el("label", "row");
      row.append(el("span", "", `${label}: ${hint}`));
      const select = el("select");
      select.name = tier;
      names.forEach((name) => {
        const option = el("option", "", data.installed.includes(name) || data.installed.includes(`${name}:latest`) ? name : `${name} (not installed)`);
        option.value = name;
        option.selected = name === data.prefs[tier];
        select.append(option);
      });
      row.append(select);
      form.append(row);
    });
    const save = el("button", "primary-button", "Save");
    save.type = "submit";
    const actions = el("div", "actions");
    actions.append(save);
    form.append(actions);
    form.addEventListener("submit", guard(async (event) => {
      event.preventDefault();
      const prefs = { ...data.prefs };
      TIERS.forEach(([tier]) => (prefs[tier] = form.elements[tier].value));
      await api("/api/models", { method: "PUT", json: prefs });
      toast("Models saved.");
      await renderModels();
    }));
    body.append(form);

    body.append(el("h4", "", "Suggested for this machine"));
    data.suggestions.forEach((item) => {
      const card = el("div", "model-card");
      const meta = el("div", "meta");
      const title = el("strong", "", item.name);
      const badge = el("span", `badge ${item.fit}`, FIT[item.fit]);
      title.append(badge);
      meta.append(title, el("div", "note", `${item.tier} tier, about ${item.gigabytes} GB. ${item.note}`));
      card.append(meta);
      if (item.installed) card.append(el("span", "note", "Installed"));
      else {
        const get = button("Download", "primary-button", async () => {
          await api("/api/models/pull", { method: "POST", json: { name: item.name } });
          await renderModels();
          pollModelJob();
        });
        get.disabled = running || data.ollama_running === false;
        card.append(get);
      }
      body.append(card);
    });

    if (data.vision) {
      body.append(el("h4", "", "Seeing"));
      body.append(el("p", "note", "Lets Kuldur look at web pages and at video frames on the Research tab. It loads only while Kuldur looks, then frees the memory. Hearing uses the built-in speech program and needs no download."));
      const card = el("div", "model-card");
      const meta = el("div", "meta");
      meta.append(el("strong", "", data.vision.name), el("div", "note", `Vision model, about ${data.vision.gigabytes} GB.`));
      card.append(meta);
      if (data.vision.installed) card.append(el("span", "note", data.vision.in_use ? "Installed, in use" : "Installed"));
      else {
        const get = button("Download", "primary-button", async () => {
          await api("/api/models/pull", { method: "POST", json: { name: data.vision.name } });
          await renderModels();
          pollModelJob();
        });
        get.disabled = running || data.ollama_running === false;
        card.append(get);
      }
      body.append(card);
    }

    body.append(el("h4", "", "Any other Ollama model"));
    const custom = el("div", "row");
    const field = el("input");
    field.type = "text";
    field.placeholder = "for example huihui_ai/qwen3-abliterated:14b";
    custom.append(field, button("Download", "primary-button", async () => {
      await api("/api/models/pull", { method: "POST", json: { name: field.value.trim() } });
      await renderModels();
      pollModelJob();
    }));
    body.append(custom);

    const chosen = new Set([data.prefs.fast, data.prefs.balanced, data.prefs.deep, data.vision && data.vision.name]);
    const spare = data.installed.filter((name) => !chosen.has(name) && !name.startsWith("nomic-embed"));
    if (spare.length) {
      body.append(el("h4", "", "Installed but not in use"));
      spare.forEach((name) => {
        const row = el("div", "row");
        row.append(el("span", "", name), button("Remove", "ghost", async () => {
          if (!window.confirm(`Remove ${name} from this machine? You can download it again later.`)) return;
          await api("/api/models/delete", { method: "POST", json: { name } });
          await renderModels();
        }));
        body.append(row);
      });
    }
    if (running) pollModelJob();
  }

  function pollModelJob() {
    window.clearTimeout(modelsTimer);
    modelsTimer = window.setTimeout(guard(async () => {
      if (!$("#settings").open) return;
      const { job } = await api("/api/models");
      const line = $("#model-job");
      if (!job || job.done) return renderModels();
      if (line) line.textContent = `Downloading ${job.id.replace(/^model:/, "")}: ${job.status} ${Math.round(job.percent)}%`;
      pollModelJob();
    }), 1000);
  }

  async function renderMemory(body, ollama) {
    body.append(el("h4", "", "Free up memory"));
    const usage = await api("/api/usage");
    body.append(el("p", "note", `In use: ${gigabytes(usage.ram.used)} of ${gigabytes(usage.ram.total)} GB. Closing programs you do not need leaves more for the model.`));
    if (ollama) {
      const loaded = usage.models.map((m) => m.name).join(", ");
      const row = el("div", "row");
      row.append(el("span", "", loaded ? `Model in memory: ${loaded}` : "No model is in memory right now."));
      const unload = button("Unload model", "ghost", async () => {
        const { unloaded } = await api("/api/models/unload", { method: "POST" });
        toast(unloaded ? "Model unloaded." : "Nothing was loaded.");
        await renderModels();
      });
      unload.disabled = !loaded;
      row.append(unload);
      body.append(row);
    }
    body.append(el("p", "note", "Programs using the most memory. Closing asks them politely, like clicking their close button, so they can ask you to save. Nothing is forced to quit, and system programs, Ollama and Kuldur are never listed as closable."));
    const { apps } = await api("/api/memory/apps");
    const list = el("div");
    const boxes = [];
    apps.forEach((app) => {
      const line = el("label", "app-line");
      const box = el("input");
      box.type = "checkbox";
      box.disabled = app.protected;
      box.value = app.name;
      boxes.push(box);
      const name = el("span", "grow", `${app.name}${app.processes > 1 ? ` (${app.processes} processes)` : ""}`);
      line.append(box, name, el("span", "note", app.protected ? "protected" : `${megabytes(app.memory)} MB`));
      list.append(line);
    });
    body.append(list);
    const result = el("p", "note");
    const close = button("Close selected programs", "primary-button", async () => {
      const names = boxes.filter((b) => b.checked).map((b) => b.value);
      if (!names.length) return toast("Tick the programs to close first.");
      if (!window.confirm(`Ask ${names.join(", ")} to close? Anything unsaved there may prompt you to save.`)) return;
      close.disabled = true;
      result.textContent = "Closing…";
      try {
        const report = await api("/api/memory/close", { method: "POST", json: { names } });
        const left = report.still_open.length ? ` Still open (probably waiting for you): ${report.still_open.join(", ")}.` : "";
        result.textContent = `Asked ${report.asked} process${report.asked === 1 ? "" : "es"} to close. Freed about ${megabytes(report.freed)} MB.${left}`;
      } finally {
        close.disabled = false;
      }
    });
    body.append(close, result);
  }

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
      const name = el("strong", "", item.label);
      if (item.optional) name.append(el("span", "badge optional", "Optional"));
      info.append(name, el("div", "note", `${item.size}. ${item.note}`));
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
  function showTakeover(on) {
    takeover.setAttribute("aria-pressed", String(on));
    takeover.textContent = on ? "Give control back" : "Take control";
    $("#live").classList.toggle("owner", on);
  }
  function showNote(status) {
    $("#takeover-note").textContent = !status.available
      ? status.kind === "fury"
        ? "Pick a Fury profile below."
        : status.kind === "safari"
          ? "Safari is for you to browse. Kuldur cannot drive it."
          : "Chrome was not found. See below."
      : status.takeover
        ? "You are in control. Kuldur is paused."
        : status.open
          ? "Kuldur is browsing. Click the page to take control."
          : "The browser starts when Kuldur searches, or press Start browser.";
  }
  async function syncBrowser() {
    try {
      const status = await api("/api/browser");
      showTakeover(status.takeover);
      renderBrowserProgram(status);
      showNote(status);
    } catch {
      $("#takeover-note").textContent = "Could not read the browser state.";
    }
  }

  // ---------------------------------------------------------------- live view
  // The browser's screen streams in as JPEG frames; the owner's mouse and keys
  // go back the same way. Any click, key or scroll hands control to the owner.
  const live = { socket: null, width: 1280, height: 860, takeover: false, running: false, frame: null, lastMove: 0 };
  const liveImg = $("#live-img");
  const liveScreen = $("#live-screen");
  const kuldurCursor = $("#kuldur-cursor");

  function liveSend(message) {
    if (live.socket && live.socket.readyState === WebSocket.OPEN) live.socket.send(JSON.stringify(message));
  }

  function liveVisible() {
    return app.classList.contains("work-open") && !$("#panel-research").hidden && !document.hidden;
  }

  function paintFrame() {
    if (live.frame && liveVisible()) {
      liveImg.src = `data:image/jpeg;base64,${live.frame}`;
      live.frame = null;
    }
  }

  function placeCursor(x, y) {
    const box = liveImg.getBoundingClientRect();
    const host = liveScreen.getBoundingClientRect();
    if (!box.width) return;
    const left = box.left - host.left + (x / live.width) * box.width;
    const top = box.top - host.top + (y / live.height) * box.height;
    kuldurCursor.style.transform = `translate(${left}px, ${top}px)`;
  }

  function onLiveMessage(message) {
    if (message.type === "frame") {
      live.width = message.width || live.width;
      live.height = message.height || live.height;
      live.frame = message.data;
      paintFrame();
      $("#live").classList.add("has-frame");
    } else if (message.type === "status") {
      live.running = message.running;
      live.takeover = message.takeover;
      $("#live").classList.toggle("running", message.running);
      if (!message.running) $("#live").classList.remove("has-frame");
      const field = $("#live-url");
      if (document.activeElement !== field) field.value = message.url && message.url !== "about:blank" ? message.url : "";
      showTakeover(message.takeover);
      if (browserStatus) showNote({ ...browserStatus, takeover: message.takeover, open: message.running });
    } else if (message.type === "cursor") {
      kuldurCursor.hidden = false;
      kuldurCursor.querySelector("span").textContent = `Kuldur · ${message.action}`;
      placeCursor(message.x, message.y);
      kuldurCursor.classList.remove("acting");
      void kuldurCursor.offsetWidth;
      kuldurCursor.classList.add("acting");
    } else if (message.type === "error") {
      toast(message.message);
    }
  }

  function connectLive() {
    if (live.socket) return;
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(`${protocol}//${window.location.host}/ws/browser`);
    live.socket = socket;
    socket.addEventListener("message", (event) => {
      try {
        onLiveMessage(JSON.parse(event.data));
      } catch {
        /* ignore a bad message */
      }
    });
    socket.addEventListener("close", () => {
      live.socket = null;
      window.setTimeout(connectLive, 1500);
    });
  }

  function pagePoint(event) {
    const box = liveImg.getBoundingClientRect();
    return {
      x: Math.round(((event.clientX - box.left) / box.width) * live.width),
      y: Math.round(((event.clientY - box.top) / box.height) * live.height),
    };
  }
  function modifierBits(event) {
    return (event.altKey ? 1 : 0) | (event.ctrlKey ? 2 : 0) | (event.metaKey ? 4 : 0) | (event.shiftKey ? 8 : 0);
  }
  const mouseButton = (event) => ["left", "middle", "right"][event.button] || "none";

  liveImg.addEventListener("pointerdown", (event) => {
    event.preventDefault();
    liveScreen.focus();
    liveImg.setPointerCapture(event.pointerId);
    liveSend({ type: "mouse", event: "mousePressed", ...pagePoint(event), button: mouseButton(event), buttons: event.buttons, clickCount: event.detail || 1, modifiers: modifierBits(event) });
  });
  liveImg.addEventListener("pointerup", (event) => {
    liveSend({ type: "mouse", event: "mouseReleased", ...pagePoint(event), button: mouseButton(event), buttons: event.buttons, clickCount: event.detail || 1, modifiers: modifierBits(event) });
  });
  liveImg.addEventListener("pointermove", (event) => {
    if (!live.takeover) return;
    const now = performance.now();
    if (now - live.lastMove < 40) return;
    live.lastMove = now;
    liveSend({ type: "mouse", event: "mouseMoved", ...pagePoint(event), button: event.buttons ? "left" : "none", buttons: event.buttons, modifiers: modifierBits(event) });
  });
  liveImg.addEventListener("contextmenu", (event) => event.preventDefault());
  liveImg.addEventListener("dragstart", (event) => event.preventDefault());
  liveScreen.addEventListener("wheel", (event) => {
    if (!live.running) return;
    event.preventDefault();
    liveSend({ type: "wheel", ...pagePoint(event), dx: event.deltaX, dy: event.deltaY, modifiers: modifierBits(event) });
  }, { passive: false });
  liveScreen.addEventListener("keydown", (event) => {
    if (!live.running) return;
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "v") return; // the paste event sends the text
    event.preventDefault();
    const plain = event.key.length === 1 && !event.ctrlKey && !event.metaKey;
    const text = plain ? event.key : event.key === "Enter" ? "\r" : "";
    liveSend({ type: "key", down: true, key: event.key, code: event.code, keyCode: event.keyCode, text, modifiers: modifierBits(event) });
  });
  liveScreen.addEventListener("keyup", (event) => {
    if (!live.running) return;
    event.preventDefault();
    liveSend({ type: "key", down: false, key: event.key, code: event.code, keyCode: event.keyCode, modifiers: modifierBits(event) });
  });
  liveScreen.addEventListener("paste", (event) => {
    const text = event.clipboardData ? event.clipboardData.getData("text") : "";
    if (text) {
      event.preventDefault();
      liveSend({ type: "text", text });
    }
  });
  $("#live-address").addEventListener("submit", guard(async (event) => {
    event.preventDefault();
    const url = $("#live-url").value.trim();
    if (!url) return;
    if (!live.running) await api("/api/browser/open", { method: "POST" });
    liveSend({ type: "navigate", url });
    $("#live-url").blur();
  }));
  $("#live-back").addEventListener("click", () => liveSend({ type: "back" }));
  $("#live-forward").addEventListener("click", () => liveSend({ type: "forward" }));
  $("#live-reload").addEventListener("click", () => liveSend({ type: "reload" }));
  $("#live-expand").addEventListener("click", () => {
    const wide = app.classList.toggle("work-wide");
    $("#live-expand").setAttribute("aria-pressed", String(wide));
  });
  document.addEventListener("visibilitychange", paintFrame);
  connectLive();

  let browserStatus = null;

  // Owner picks a browser; picking one opens it (Fury opens once a profile is picked).
  async function chooseBrowser(kind, furyProfile) {
    await api("/api/browser", { method: "PUT", json: { kind, fury_profile: furyProfile || null } });
    await syncBrowser();
    if (!browserStatus) return;
    if (kind === "safari" || browserStatus.available) {
      await api("/api/browser/open", { method: "POST" });
      await syncBrowser();
    }
  }

  function renderBrowserProgram(status) {
    browserStatus = status;
    $$("#browser-choices button").forEach((b) => {
      b.setAttribute("aria-checked", String(b.dataset.kind === status.kind));
      if (b.dataset.kind === "safari") {
        b.disabled = status.os !== "macos";
        b.title = status.os === "macos" ? "" : "Safari is only on a Mac";
      }
    });
    const body = $("#browser-program-body");
    body.textContent = "";
    if (status.kind === "chrome") renderChrome(body, status);
    else if (status.kind === "safari") renderSafari(body, status);
    else renderFury(body, status);
  }

  function renderChrome(body, status) {
    if (status.executable) {
      body.append(el("p", "note", `Kuldur uses: ${status.executable}`));
    } else {
      const p = el("p", "note warn", "Google Chrome is not installed on this computer. ");
      const a = el("a", "", "Download Chrome");
      a.href = "https://www.google.com/chrome/";
      a.target = "_blank";
      a.rel = "noopener";
      p.append(a, document.createTextNode(", or choose Fury (AD)."));
      body.append(p);
    }
    const own = el("label", "check");
    const box = el("input");
    box.type = "checkbox";
    box.checked = !!status.window;
    box.addEventListener("change", guard(async () => {
      await api("/api/browser", { method: "PUT", json: { window: box.checked } });
      await syncBrowser();
    }));
    own.append(box, document.createTextNode(" Also show Chrome in a window of its own (it restarts)"));
    body.append(own);
    const more = el("details", "browser-more");
    more.append(el("summary", "", "Use another Chromium browser (Edge, Brave, Arc...)"));
    const save = async (path) => {
      await api("/api/browser", { method: "PUT", json: { path } });
      await syncBrowser();
    };
    status.candidates.forEach((c) => {
      const row = el("div", "row");
      row.append(el("span", "", c.label));
      const use = button(c.path === status.executable ? "In use" : "Use this", "ghost", () => save(c.path));
      use.disabled = c.path === status.executable;
      row.append(use);
      more.append(row);
    });
    const custom = el("div", "row");
    const field = el("input");
    field.type = "text";
    field.placeholder = status.os === "macos" ? "/Applications/Google Chrome.app" : "Full path to the program";
    custom.append(field, button("Save", "primary-button", () => save(field.value)));
    more.append(custom, button("Use automatic detection", "ghost", () => save(null)));
    body.append(more);
  }

  function renderSafari(body, status) {
    body.append(el("p", "note", "Safari opens for you to browse. Kuldur cannot drive Safari: Apple does not let other programs control it this way."));
    body.append(el("p", "note", status.executable
      ? "When Kuldur searches by itself it uses Chrome in its own window."
      : "Kuldur cannot search by itself until Google Chrome is installed or Fury (AD) is chosen."));
  }

  let furyRender = 0;
  async function renderFury(body, status) {
    if (!status.fury_installed) {
      body.append(el("p", "note warn", "Fury is not installed on this computer. Install Fury, open it once, then come back here."));
      return;
    }
    const ticket = ++furyRender;
    const list = el("div", "fury-list");
    list.append(el("p", "note", "Reading your Fury profiles..."));
    body.append(list, furyGuide());
    const answer = await api("/api/browser/fury").catch((e) => ({ profiles: [], error: e.message }));
    if (ticket !== furyRender) return; // a newer render replaced this one
    list.textContent = "";
    if (answer.error) list.append(el("p", "note warn", answer.error));
    if (!answer.profiles.length) {
      list.append(el("p", "note", "No Fury profiles yet. Create one below. No Fury account or server is needed."));
      return;
    }
    list.append(el("p", "note", "Pick the profile Kuldur should use. It opens right away."));
    answer.profiles.forEach((p) => {
      const row = el("div", "row fury-profile");
      const chosen = p.id === status.fury_profile;
      row.append(el("span", "", p.name), el("span", "chip", p.proxy || "no proxy"));
      const label = chosen ? (status.open ? "In use" : "Open") : "Use this";
      const use = button(label, chosen ? "primary-button" : "ghost", async () => {
        await chooseBrowser("fury", p.id);
        toast(`Opened ${p.name} with Fury.`);
      });
      use.disabled = chosen && status.open;
      row.append(use);
      list.append(row);
    });
  }

  function furyGuide() {
    const box = el("div", "fury-guide");
    box.append(el("h4", "", "Create a Fury profile"));
    const steps = el("ol");
    [
      "Give it a name, for example the account it will hold.",
      "Add a proxy if you have one. Fury sends the profile's traffic through it; without one it uses this computer's own address.",
      "Press Create. The profile shows up in the list above and in the Fury window, and Kuldur opens it.",
    ].forEach((t) => steps.append(el("li", "", t)));
    const name = el("input");
    name.type = "text";
    name.placeholder = "Profile name";
    const proxy = el("input");
    proxy.type = "text";
    proxy.placeholder = "Proxy (optional), e.g. socks5://user:pass@host:port";
    const create = button("Create", "primary-button", async () => {
      if (!name.value.trim()) throw new Error("Give the profile a name.");
      create.disabled = true;
      try {
        const made = await api("/api/browser/fury", { method: "POST", json: { name: name.value, proxy: proxy.value || null } });
        toast(`Created ${name.value.trim()}.`);
        if (made.id) await chooseBrowser("fury", made.id);
        else await syncBrowser();
      } finally {
        create.disabled = false;
      }
    });
    const form = el("div", "fury-form");
    form.append(name, proxy, create);
    box.append(steps, form);
    return box;
  }

  $$("#browser-choices button").forEach((b) =>
    b.addEventListener("click", guard(() => chooseBrowser(b.dataset.kind))),
  );

  $("#open-browser").addEventListener("click", guard(async () => {
    await api("/api/browser/open", { method: "POST" });
    await syncBrowser();
  }));
  takeover.addEventListener("click", guard(async () => {
    const on = takeover.getAttribute("aria-pressed") !== "true";
    if (on) await api("/api/browser/open", { method: "POST" });
    if (!send({ type: "takeover", on })) {
      toast("Not connected to Kuldur. Reload the page and try again.");
      return;
    }
    showTakeover(on);
    if (on) liveScreen.focus();
    window.setTimeout(guard(syncBrowser), 150);
  }));

  // ------------------------------------------------------------ live: seeing and listening

  const watching = { socket: null, on: false, status: null };
  const watchFields = { computer: "#watch-computer", microphone: "#watch-microphone", hands_free: "#watch-hands-free", look: "#watch-look" };
  const watchSend = (message) => {
    if (watching.socket?.readyState !== WebSocket.OPEN) return toast("Kuldur is not connected.");
    watching.socket.send(JSON.stringify(message));
  };

  function watchOptions() {
    const options = Object.fromEntries(Object.entries(watchFields).map(([name, field]) => [name, $(field).checked]));
    const target = $("#watch-target").value;
    options.watch = target ? JSON.parse(target) : null;
    return { type: "set", options, language: $("#watch-language").value };
  }

  // The switches always show what is really on.
  function showWatching(status) {
    watching.on = status.on;
    watching.status = status;
    const { options, mine } = status;
    const heard = [options?.computer && "computer sound", options?.microphone && (options.hands_free ? "your microphone (hands-free)" : "your microphone")].filter(Boolean);
    const parts = [heard.length && `hearing ${heard.join(" and ")}`, status.watching && `watching ${status.watching}`].filter(Boolean);
    $("#watch-label").textContent = status.on ? `Live: ${parts.join(", ")}${mine ? "" : " (started in another window)"}` : "";
    $("#watch-bar").hidden = !status.on;
    $("#watch-open").setAttribute("aria-pressed", String(status.on));
    // Begins with "Kuldur - " so Kuldur still recognises its own window.
    document.title = status.on ? "Kuldur - Live is on" : "Kuldur";
    if (status.on) {
      Object.entries(watchFields).forEach(([name, field]) => ($(field).checked = options[name]));
      const target = options.watch ? JSON.stringify(options.watch) : "";
      const choice = $("#watch-target");
      if (target && ![...choice.options].some((o) => o.value === target)) choice.append(new Option(status.watching, target));
      choice.value = target;
    } else {
      hush();
      $("#watch-captions").textContent = "";
    }
    $("#watch-start").textContent = status.on ? "Stop Live" : "Start Live";
    $$("#watch-form input, #watch-form select").forEach((field) => (field.disabled = status.on && !mine));
    linkFields();
    $("#watch-problems").replaceChildren(...Object.values(status.problems || {}).map((text) => el("p", "error-text", text)));
  }

  function linkFields() {
    if (watching.on && !watching.status.mine) return;
    $("#watch-hands-free").disabled = !$("#watch-microphone").checked;
    $("#watch-look").disabled = !$("#watch-target").value;
    if (!$("#watch-microphone").checked) $("#watch-hands-free").checked = false;
    if (!$("#watch-target").value) $("#watch-look").checked = false;
  }

  function addCaption(source, text, note = "") {
    const list = $("#watch-captions");
    const atEnd = list.scrollHeight - list.scrollTop - list.clientHeight < 60;
    const line = el("li");
    line.dataset.source = source;
    const names = { computer: "Computer", microphone: "Microphone", screen: "Screen", picture: "Picture" };
    line.append(el("span", "who", `${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })} ${names[source] || source}`), el("span", "", text));
    if (note) line.append(el("span", "who", note));
    list.append(line);
    while (list.childElementCount > 200) list.firstElementChild.remove();
    if (atEnd) list.scrollTop = list.scrollHeight;
  }

  function onWatchMessage(message) {
    if (message.type === "status") showWatching(message);
    else if (message.type === "caption" || message.type === "seen") addCaption(message.source, message.text);
    else if (message.type === "unsent") addCaption("microphone", message.text, `Not sent: ${message.reason}.`);
    else if (message.type === "say") {
      // An open approval is only ever answered with a click.
      if (state.running || state.approvals.size) addCaption("microphone", message.text, "Not sent: Kuldur was still working.");
      else submit(message.text);
    } else if (message.type === "error") {
      toast(message.message);
      if (watching.status) showWatching(watching.status);
    }
  }

  // Live follows the computer Kuldur runs on, so it is only offered there.
  function connectWatch() {
    if (!["127.0.0.1", "localhost", "[::1]"].includes(window.location.hostname)) return;
    $("#watch-open").hidden = false;
    $("#watch-tab").hidden = false;
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    const socket = new WebSocket(`${protocol}//${window.location.host}/ws/live`);
    watching.socket = socket;
    socket.addEventListener("message", (event) => onWatchMessage(JSON.parse(event.data)));
    socket.addEventListener("close", () => {
      showWatching({ on: false });
      window.setTimeout(connectWatch, 1500);
    });
  }

  const listWindows = guard(async () => {
    const found = await api("/api/live/windows");
    if (!found.available) {
      $("#watch-problems").replaceChildren(el("p", "note", found.why));
      $("#watch-start").disabled = true;
      return;
    }
    if (!found.voice) ["#watch-computer", "#watch-microphone"].forEach((field) => {
      $(field).disabled = true;
      $(field).parentElement.title = "Needs whisper-cli and ggml-base.bin in tools/whisper";
    });
    const choice = $("#watch-target");
    const chosen = choice.value;
    const name = (w) => `${w.program}: ${w.title}${w.minimized ? " (minimized)" : ""}`;
    choice.replaceChildren(
      new Option("Nothing", ""),
      new Option("The main screen", JSON.stringify({ screen: 0 })),
      ...found.windows.map((w) => new Option(name(w), JSON.stringify({ window: w.id }))),
    );
    choice.value = chosen;
    if (choice.selectedIndex < 0) choice.value = "";
    linkFields();
  });

  // Only voices on this computer: some browsers offer voices that send the text away.
  function readAloud(text) {
    if (!text || !watching.on || !watching.status.mine || !$("#watch-aloud").checked) return;
    const voices = window.speechSynthesis?.getVoices().filter((v) => v.localService) || [];
    const language = $("#watch-language").value || navigator.language.slice(0, 2);
    const voice = voices.find((v) => v.lang.startsWith(language)) || voices[0];
    if (!voice) return toast("This browser has no voice of its own to read aloud.");
    const plain = text.replace(/```[\s\S]*?```/g, " (code) ").replace(/https?:\S+/g, " (link) ").replace(/[*_`#>|]/g, "").slice(0, 1500);
    const speech = new SpeechSynthesisUtterance(plain);
    speech.voice = voice;
    speech.lang = voice.lang;
    const finish = () => window.setTimeout(() => !window.speechSynthesis.speaking && watching.on && watchSend({ type: "speaking", on: false }), 400);
    speech.addEventListener("end", finish);
    speech.addEventListener("error", finish);
    // Told first, so Kuldur does not take its own voice for yours.
    watchSend({ type: "speaking", on: true });
    window.speechSynthesis.speak(speech);
  }

  function hush() {
    window.speechSynthesis?.cancel();
  }

  $("#watch-open").addEventListener("click", () => {
    openWork(true);
    selectTab("watch");
  });
  $("#watch-stop").addEventListener("click", () => watchSend({ type: "stop" }));
  $("#watch-form").addEventListener("submit", (event) => {
    event.preventDefault();
    if (watching.on) return watchSend({ type: "stop" });
    const request = watchOptions();
    if (!request.options.computer && !request.options.microphone && !request.options.watch) return toast("Choose what Kuldur should hear or watch.");
    watchSend(request);
  });
  [...Object.values(watchFields), "#watch-target", "#watch-language"].forEach((field) =>
    $(field).addEventListener("change", () => {
      linkFields();
      if (watching.on) watchSend(watchOptions());
    }),
  );
  $("#watch-target").addEventListener("pointerenter", () => listWindows());
  $("#watch-aloud").addEventListener("change", (event) => !event.target.checked && hush());
  connectWatch();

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
