(() => {
  "use strict";

  const MAX_IMAGE_BYTES = 7 * 1024 * 1024;
  const MIN_PASSWORD_CHARS = 8;
  const MAX_PASSWORD_CHARS = 128;
  const ALLOWED_TYPES = new Set(["image/png", "image/webp", "image/jpeg", "image/gif"]);

  const loginPanel = document.getElementById("login-panel");
  const loginForm = document.getElementById("login-form");
  const usernameInput = document.getElementById("username-input");
  const passwordInput = document.getElementById("password-input");
  const loginError = document.getElementById("login-error");
  const passwordPanel = document.getElementById("password-panel");
  const passwordPanelTitle = document.getElementById("password-panel-title");
  const passwordPanelHint = document.getElementById("password-panel-hint");
  const passwordForm = document.getElementById("password-form");
  const currentPasswordGroup = document.getElementById("current-password-group");
  const currentPasswordInput = document.getElementById("current-password-input");
  const newPasswordInput = document.getElementById("new-password-input");
  const confirmPasswordInput = document.getElementById("confirm-password-input");
  const passwordError = document.getElementById("password-error");
  const passwordCancelButton = document.getElementById("password-cancel-button");
  const sessionInfo = document.getElementById("session-info");
  const refreshButton = document.getElementById("refresh-button");
  const changePasswordButton = document.getElementById("change-password-button");
  const logoutButton = document.getElementById("logout-button");
  const managerPanel = document.getElementById("manager-panel");
  const searchInput = document.getElementById("search-input");
  const uploadTrigger = document.getElementById("upload-trigger");
  const uploadInput = document.getElementById("upload-input");
  const dropZone = document.getElementById("drop-zone");
  const statusBar = document.getElementById("status-bar");
  const statusText = document.getElementById("status-text");
  const errorBanner = document.getElementById("error-banner");
  const imageCount = document.getElementById("image-count");
  const emptyState = document.getElementById("empty-state");
  const emptyMessage = document.getElementById("empty-message");
  const loadingState = document.getElementById("loading-state");
  const imageGrid = document.getElementById("image-grid");
  const pagination = document.getElementById("pagination");
  const prevPageButton = document.getElementById("prev-page");
  const nextPageButton = document.getElementById("next-page");
  const pageInfo = document.getElementById("page-info");
  const pageSizeSelect = document.getElementById("page-size");
  const apiKeysButton = document.getElementById("api-keys-button");
  const apiKeysPanel = document.getElementById("api-keys-panel");
  const apiKeysBackButton = document.getElementById("api-keys-back-button");
  const apiKeysRefreshButton = document.getElementById("api-keys-refresh-button");
  const apiKeysStatus = document.getElementById("api-keys-status");
  const apiKeysStatusText = document.getElementById("api-keys-status-text");
  const apiKeysError = document.getElementById("api-keys-error");
  const apiKeyCreateForm = document.getElementById("api-key-create-form");
  const apiKeyCreateSubmit = apiKeyCreateForm.querySelector("button[type='submit']");
  const apiKeyNameInput = document.getElementById("api-key-name-input");
  const apiKeyExpirySelect = document.getElementById("api-key-expiry-select");
  const apiKeyCustomDaysField = document.getElementById("api-key-custom-days-field");
  const apiKeyCustomDaysInput = document.getElementById("api-key-custom-days-input");
  const apiKeyCreated = document.getElementById("api-key-created");
  const apiKeyCreatedValue = document.getElementById("api-key-created-value");
  const apiKeyCopyButton = document.getElementById("api-key-copy-button");
  const apiKeyCount = document.getElementById("api-key-count");
  const apiKeyEmpty = document.getElementById("api-key-empty");
  const apiKeyList = document.getElementById("api-key-list");
  const confirmDialog = document.getElementById("confirm-dialog");
  const confirmDialogTitle = document.getElementById("confirm-dialog-title");
  const confirmDialogMessage = document.getElementById("confirm-dialog-message");
  const confirmDialogOk = document.getElementById("confirm-dialog-ok");
  const confirmDialogCancel = document.getElementById("confirm-dialog-cancel");

  let csrfToken = "";
  let sessionUsername = "";
  let mustChangePassword = false;
  let images = [];
  let total = 0;
  let totalPages = 0;
  let page = 1;
  let pageSize = 24;
  let query = "";
  let searchTimer = null;
  let reloadQueued = false;
  let uploadBusy = false;
  let loading = false;
  let apiKeys = [];
  let apiKeysLoading = false;

  function showLoginError(message) {
    loginError.textContent = message || "";
    loginError.hidden = !message;
  }

  function showPasswordError(message) {
    passwordError.textContent = message || "";
    passwordError.hidden = !message;
  }

  function showLoginPanel(message) {
    loginPanel.hidden = false;
    passwordPanel.hidden = true;
    managerPanel.hidden = true;
    apiKeysPanel.hidden = true;
    sessionInfo.hidden = true;
    apiKeysButton.hidden = true;
    showLoginError(message || "");
    showPasswordError("");
    if (!usernameInput.value) {
      usernameInput.value = "admin";
    }
  }

  function showPasswordPanel(forced) {
    loginPanel.hidden = true;
    passwordPanel.hidden = false;
    managerPanel.hidden = true;
    apiKeysPanel.hidden = true;
    sessionInfo.hidden = false;
    refreshButton.hidden = forced;
    apiKeysButton.hidden = true;
    changePasswordButton.hidden = forced;
    clearCreatedApiKey();
    passwordCancelButton.hidden = forced;
    currentPasswordGroup.hidden = forced;
    passwordPanelTitle.textContent = forced ? "设置新密码" : "修改密码";
    passwordPanelHint.textContent = forced
      ? "首次登录必须设置新密码（8–128 个字符）。"
      : "请输入当前密码和新密码（8–128 个字符）。";
    currentPasswordInput.value = "";
    newPasswordInput.value = "";
    confirmPasswordInput.value = "";
    showPasswordError("");
    newPasswordInput.focus();
  }

  function showManagerPanel() {
    loginPanel.hidden = true;
    passwordPanel.hidden = true;
    managerPanel.hidden = false;
    apiKeysPanel.hidden = true;
    sessionInfo.hidden = false;
    refreshButton.hidden = false;
    apiKeysButton.hidden = false;
    changePasswordButton.hidden = false;
    clearCreatedApiKey();
    setApiKeysStatus("");
    clearApiKeysError();
  }

  function showApiKeysPanel() {
    loginPanel.hidden = true;
    passwordPanel.hidden = true;
    managerPanel.hidden = true;
    apiKeysPanel.hidden = false;
    sessionInfo.hidden = false;
    refreshButton.hidden = true;
    apiKeysButton.hidden = false;
    changePasswordButton.hidden = false;
    clearApiKeysError();
  }

  function updateSession(info) {
    csrfToken = typeof info.csrf_token === "string" ? info.csrf_token : "";
    sessionUsername = typeof info.username === "string" ? info.username : "";
    mustChangePassword = Boolean(info.must_change_password);
  }

  function resetSession() {
    if (searchTimer) {
      clearTimeout(searchTimer);
      searchTimer = null;
    }
    csrfToken = "";
    sessionUsername = "";
    mustChangePassword = false;
    images = [];
    total = 0;
    totalPages = 0;
    page = 1;
    pageSize = 24;
    query = "";
    reloadQueued = false;
    loading = false;
    searchInput.value = "";
    imageGrid.replaceChildren();
    imageCount.textContent = "";
    pagination.hidden = true;
    emptyState.hidden = true;
    loadingState.hidden = true;
    setStatus("");
    clearError();
    showPasswordError("");
    apiKeys = [];
    apiKeysLoading = false;
    apiKeyList.replaceChildren();
    apiKeyCount.textContent = "";
    apiKeyEmpty.hidden = true;
    apiKeyNameInput.value = "";
    apiKeyExpirySelect.value = "90";
    apiKeyCustomDaysField.hidden = true;
    apiKeyCustomDaysInput.value = "30";
    setApiKeysStatus("");
    clearApiKeysError();
    clearCreatedApiKey();
    apiKeysPanel.hidden = true;
    apiKeysButton.hidden = true;
  }

  function setApiKeysStatus(message) {
    apiKeysStatusText.textContent = message || "";
    apiKeysStatus.hidden = !message;
  }

  function showApiKeysError(message) {
    apiKeysError.textContent = message || "";
    apiKeysError.hidden = !message;
  }

  function clearApiKeysError() {
    apiKeysError.textContent = "";
    apiKeysError.hidden = true;
  }

  function clearCreatedApiKey() {
    apiKeyCreatedValue.value = "";
    apiKeyCreated.hidden = true;
  }

  function setStatus(message) {
    statusText.textContent = message || "";
    statusBar.hidden = !message;
  }

  function showError(message) {
    errorBanner.textContent = message || "";
    errorBanner.hidden = !message;
  }

  function clearError() {
    errorBanner.textContent = "";
    errorBanner.hidden = true;
  }

  function imageUrl(item) {
    return item.url || `/i/${encodeURIComponent(item.id)}`;
  }

  function thumbnailUrl(item) {
    return item.thumbnail_url || `/api/v2/images/${encodeURIComponent(item.id)}/thumbnail`;
  }

  function encodeV2ImagePath(id) {
    return "/api/v2/images/" + encodeURIComponent(id);
  }

  function formatBytes(bytes) {
    if (!Number.isFinite(bytes) || bytes < 0) {
      return "未知大小";
    }
    if (bytes < 1024) {
      return `${bytes} B`;
    }
    const units = ["KiB", "MiB", "GiB"];
    let value = bytes / 1024;
    let unitIndex = 0;
    while (value >= 1024 && unitIndex < units.length - 1) {
      value /= 1024;
      unitIndex += 1;
    }
    return `${value.toFixed(value >= 10 ? 1 : 2)} ${units[unitIndex]}`;
  }

  function formatTime(seconds) {
    if (!Number.isFinite(seconds) || seconds <= 0) {
      return "未知时间";
    }
    return new Date(seconds * 1000).toLocaleString("zh-CN", { hour12: false });
  }

  function formatOptionalTime(seconds, fallback) {
    if (!Number.isFinite(seconds) || seconds <= 0) {
      return fallback;
    }
    return formatTime(seconds);
  }

  function apiKeyStatusLabel(status) {
    if (status === "active") {
      return "有效";
    }
    if (status === "expired") {
      return "已过期";
    }
    if (status === "revoked") {
      return "已撤销";
    }
    return status || "未知";
  }

  function isSafeMethod(method) {
    return method === "GET" || method === "HEAD" || method === "OPTIONS";
  }

  async function apiFetch(url, options = {}) {
    const method = (options.method || "GET").toUpperCase();
    const headers = new Headers(options.headers || {});
    if (!isSafeMethod(method) && csrfToken) {
      headers.set("X-CSRF-Token", csrfToken);
    }
    try {
      return await fetch(url, {
        ...options,
        method,
        headers,
        credentials: "same-origin",
      });
    } catch (_error) {
      throw new Error("无法连接到服务，请检查网络后重试");
    }
  }

  async function parseErrorCode(response) {
    try {
      const data = await response.clone().json();
      return typeof data.error === "string" ? data.error : "";
    } catch (_error) {
      return "";
    }
  }

  async function handleAuthStatus(response) {
    if (response.status === 401) {
      resetSession();
      showLoginPanel("登录已失效，请重新登录。");
      return true;
    }
    if (response.status === 403) {
      const code = await parseErrorCode(response);
      if (code === "password_change_required") {
        mustChangePassword = true;
        showPasswordPanel(true);
      } else {
        showError("操作被拒绝（HTTP 403），请刷新页面或重新登录后重试。");
      }
      return true;
    }
    return false;
  }

  function createButton(label, className, onClick) {
    const button = document.createElement("button");
    button.type = "button";
    button.className = `button small ${className}`;
    button.textContent = label;
    button.addEventListener("click", onClick);
    return button;
  }

  async function copyToClipboard(text) {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return;
    }
    const textarea = document.createElement("textarea");
    textarea.value = text;
    textarea.setAttribute("readonly", "");
    textarea.className = "clipboard-helper";
    document.body.appendChild(textarea);
    textarea.select();
    const copied = document.execCommand("copy");
    document.body.removeChild(textarea);
    if (!copied) {
      throw new Error("复制失败，请手动复制链接");
    }
  }

  function confirmAction({ title, message, confirmLabel = "确认", cancelLabel = "取消" }) {
    if (!confirmDialog || typeof confirmDialog.showModal !== "function") {
      return Promise.resolve(false);
    }
    confirmDialogTitle.textContent = title || "确认操作";
    confirmDialogMessage.textContent = message || "";
    confirmDialogOk.textContent = confirmLabel;
    confirmDialogCancel.textContent = cancelLabel;
    confirmDialog.returnValue = "";
    return new Promise((resolve) => {
      const handleClose = () => {
        confirmDialog.removeEventListener("close", handleClose);
        resolve(confirmDialog.returnValue === "confirm");
      };
      confirmDialog.addEventListener("close", handleClose);
      confirmDialog.showModal();
      confirmDialogCancel.focus();
    });
  }

  if (confirmDialog) {
    confirmDialog.addEventListener("click", (event) => {
      if (event.target === confirmDialog) {
        confirmDialog.close("cancel");
      }
    });
  }

  function createImageCard(item) {
    const card = document.createElement("article");
    card.className = "image-card";
    const originalUrl = imageUrl(item);
    const displayPath = item.path || item.id;

    const thumbLink = document.createElement("a");
    thumbLink.className = "thumb-link";
    thumbLink.href = originalUrl;
    thumbLink.target = "_blank";
    thumbLink.rel = "noopener noreferrer";

    const image = document.createElement("img");
    image.src = thumbnailUrl(item);
    image.alt = displayPath;
    image.loading = "lazy";
    image.decoding = "async";
    image.addEventListener(
      "error",
      () => {
        if (image.dataset.fallback === "1") {
          return;
        }
        image.dataset.fallback = "1";
        image.src = originalUrl;
      },
      { once: true }
    );
    thumbLink.appendChild(image);

    const body = document.createElement("div");
    body.className = "card-body";

    const path = document.createElement("div");
    path.className = "image-path";
    path.title = displayPath;
    path.textContent = displayPath;

    const meta = document.createElement("div");
    meta.className = "image-meta";
    meta.textContent = `${formatBytes(item.size)} · ${formatTime(item.created_at ?? item.modified)}`;

    const actions = document.createElement("div");
    actions.className = "card-actions";

    const copyButton = createButton("复制链接", "secondary", async () => {
      try {
        const absoluteUrl = new URL(originalUrl, window.location.origin).toString();
        await copyToClipboard(absoluteUrl);
        setStatus(`已复制链接：${absoluteUrl}`);
      } catch (error) {
        showError(error instanceof Error ? error.message : "复制失败");
      }
    });

    const copyMarkdownButton = createButton("复制 Markdown", "secondary", async () => {
      try {
        const absoluteUrl = new URL(originalUrl, window.location.origin).toString();
        const markdown = `![图片](${absoluteUrl})`;
        await copyToClipboard(markdown);
        setStatus(`已复制 Markdown：${markdown}`);
      } catch (error) {
        showError(error instanceof Error ? error.message : "复制失败");
      }
    });

    const deleteButton = createButton("删除", "danger", async () => {
      if (uploadBusy) {
        showError("正在上传图片，请等待上传完成后再删除");
        return;
      }
      const confirmed = await confirmAction({
        title: "删除图片",
        message: `确定删除这张图片？\n${displayPath}`,
        confirmLabel: "删除",
      });
      if (!confirmed) {
        return;
      }
      deleteButton.disabled = true;
      clearError();
      try {
        const response = await apiFetch(encodeV2ImagePath(item.id), { method: "DELETE" });
        if (await handleAuthStatus(response)) {
          deleteButton.disabled = false;
          return;
        }
        if (!response.ok) {
          throw new Error(`删除失败（HTTP ${response.status}）`);
        }
        const removedPath = displayPath;
        if (images.length <= 1 && page > 1) {
          page -= 1;
        }
        await loadImages();
        setStatus(`已删除：${removedPath}`);
      } catch (error) {
        showError(error instanceof Error ? error.message : "删除失败");
        deleteButton.disabled = false;
      }
    });

    actions.append(copyButton, copyMarkdownButton, deleteButton);
    body.append(path, meta, actions);
    card.append(thumbLink, body);
    return card;
  }

  function updatePagination() {
    const pageCount = Math.max(1, totalPages);
    pagination.hidden = total === 0;
    pageInfo.textContent = `第 ${Math.min(page, pageCount)} / ${pageCount} 页 · 共 ${total} 张`;
    prevPageButton.disabled = page <= 1;
    nextPageButton.disabled = page >= pageCount;
    pageSizeSelect.value = String(pageSize);
  }

  function renderImages() {
    imageGrid.replaceChildren();
    for (const item of images) {
      imageGrid.appendChild(createImageCard(item));
    }

    imageCount.textContent = total === 0 ? "" : `共 ${total} 张`;
    loadingState.hidden = true;
    emptyState.hidden = images.length > 0;
    if (images.length === 0) {
      emptyMessage.textContent = query ? "没有匹配的图片。" : "还没有上传图片。";
    }
    updatePagination();
  }

  function renderApiKeys() {
    apiKeyList.replaceChildren();
    apiKeyCount.textContent = apiKeys.length > 0 ? `共 ${apiKeys.length} 个` : "";
    apiKeyEmpty.hidden = apiKeys.length > 0;
    for (const item of apiKeys) {
      const row = document.createElement("tr");

      const nameCell = document.createElement("td");
      nameCell.textContent = item.name || "";

      const prefixCell = document.createElement("td");
      prefixCell.className = "api-key-prefix";
      prefixCell.textContent = item.prefix || "";

      const createdCell = document.createElement("td");
      createdCell.textContent = formatOptionalTime(item.created_at, "未知时间");

      const expiresCell = document.createElement("td");
      expiresCell.textContent = item.expires_at ? formatTime(item.expires_at) : "永不过期";

      const lastUsedCell = document.createElement("td");
      lastUsedCell.textContent = formatOptionalTime(item.last_used_at, "从未使用");

      const statusCell = document.createElement("td");
      const badge = document.createElement("span");
      badge.className = `status-badge status-${item.status || "unknown"}`;
      badge.textContent = apiKeyStatusLabel(item.status);
      statusCell.appendChild(badge);

      const actionsCell = document.createElement("td");
      const actions = document.createElement("div");
      actions.className = "key-actions";
      if (item.status !== "revoked") {
        const revokeButton = createButton("撤销", "secondary", async () => {
          const confirmed = await confirmAction({
            title: "撤销 API Key",
            message: `确定撤销 API Key「${item.name}」？撤销后使用该 Key 的请求会立即失败。`,
            confirmLabel: "撤销",
          });
          if (!confirmed) {
            return;
          }
          revokeButton.disabled = true;
          clearApiKeysError();
          try {
            const response = await apiFetch(
              `/api/v2/api-keys/${encodeURIComponent(item.id)}/revoke`,
              { method: "POST" }
            );
            if (await handleAuthStatus(response)) {
              return;
            }
            if (!response.ok) {
              throw new Error(`撤销失败（HTTP ${response.status}）`);
            }
            setApiKeysStatus(`已撤销 API Key：${item.name}`);
            await loadApiKeys();
          } catch (error) {
            showApiKeysError(error instanceof Error ? error.message : "撤销失败");
            revokeButton.disabled = false;
          }
        });
        actions.appendChild(revokeButton);
      }
      const deleteButton = createButton("删除", "danger", async () => {
        const confirmed = await confirmAction({
          title: "删除 API Key",
          message: `确定永久删除 API Key「${item.name}」？`,
          confirmLabel: "删除",
        });
        if (!confirmed) {
          return;
        }
        deleteButton.disabled = true;
        clearApiKeysError();
        try {
          const response = await apiFetch(`/api/v2/api-keys/${encodeURIComponent(item.id)}`, {
            method: "DELETE",
          });
          if (await handleAuthStatus(response)) {
            return;
          }
          if (!response.ok) {
            throw new Error(`删除失败（HTTP ${response.status}）`);
          }
          setApiKeysStatus(`已删除 API Key：${item.name}`);
          await loadApiKeys();
        } catch (error) {
          showApiKeysError(error instanceof Error ? error.message : "删除失败");
          deleteButton.disabled = false;
        }
      });
      actions.appendChild(deleteButton);
      actionsCell.appendChild(actions);

      row.append(
        nameCell,
        prefixCell,
        createdCell,
        expiresCell,
        lastUsedCell,
        statusCell,
        actionsCell
      );
      apiKeyList.appendChild(row);
    }
  }

  async function loadApiKeys() {
    if (apiKeysLoading) {
      return;
    }
    apiKeysLoading = true;
    clearApiKeysError();
    try {
      const response = await apiFetch("/api/v2/api-keys");
      if (await handleAuthStatus(response)) {
        return;
      }
      if (!response.ok) {
        throw new Error(`加载 API Keys 失败（HTTP ${response.status}）`);
      }
      const data = await response.json();
      apiKeys = Array.isArray(data.items) ? data.items : [];
      renderApiKeys();
    } catch (error) {
      showApiKeysError(error instanceof Error ? error.message : "加载 API Keys 失败");
    } finally {
      apiKeysLoading = false;
    }
  }

  async function loadSession() {
    clearError();
    try {
      const response = await apiFetch("/api/session");
      if (response.status === 401) {
        resetSession();
        showLoginPanel("");
        return;
      }
      if (!response.ok) {
        resetSession();
        showLoginPanel(`读取会话失败（HTTP ${response.status}）`);
        return;
      }
      const info = await response.json();
      updateSession(info);
      if (mustChangePassword) {
        showPasswordPanel(true);
      } else {
        showManagerPanel();
        await loadImages();
      }
    } catch (error) {
      resetSession();
      showLoginPanel(error instanceof Error ? error.message : "无法读取会话");
    }
  }

  async function loadImages() {
    if (loading) {
      reloadQueued = true;
      return;
    }
    loading = true;
    clearError();
    loadingState.hidden = false;
    emptyState.hidden = true;
    try {
      const params = new URLSearchParams();
      params.set("page", String(page));
      params.set("page_size", String(pageSize));
      if (query) {
        params.set("q", query);
      }
      const response = await apiFetch(`/api/v2/images?${params.toString()}`);
      if (await handleAuthStatus(response)) {
        return;
      }
      if (!response.ok) {
        throw new Error(`加载图片列表失败（HTTP ${response.status}）`);
      }
      const data = await response.json();
      images = Array.isArray(data.items) ? data.items : [];
      total = Number.isFinite(data.total) ? data.total : images.length;
      totalPages = Number.isFinite(data.total_pages) ? data.total_pages : 0;
      if (Number.isFinite(data.page) && data.page > 0) {
        page = data.page;
      }
      if (totalPages > 0 && page > totalPages) {
        page = totalPages;
        reloadQueued = true;
        return;
      }
      renderImages();
    } catch (error) {
      loadingState.hidden = true;
      showError(error instanceof Error ? error.message : "加载图片列表失败");
    } finally {
      loading = false;
      if (reloadQueued) {
        reloadQueued = false;
        loadImages();
      }
    }
  }

  function mimeForFile(file) {
    if (ALLOWED_TYPES.has(file.type)) {
      return file.type;
    }
    const ext = (file.name.split(".").pop() || "").toLowerCase();
    const byExt = {
      png: "image/png",
      jpg: "image/jpeg",
      jpeg: "image/jpeg",
      webp: "image/webp",
      gif: "image/gif",
    };
    return byExt[ext] || "";
  }

  function validateFile(file) {
    if (!mimeForFile(file)) {
      return "不支持的图片类型（仅支持 png/webp/jpg/jpeg/gif）";
    }
    if (file.size > MAX_IMAGE_BYTES) {
      return "图片大小超过 7 MiB 限制";
    }
    return "";
  }

  function mapUploadError(status) {
    if (status === 400 || status === 415) {
      return "图片格式不正确或不受支持";
    }
    if (status === 408) {
      return "上传超时，请重试";
    }
    if (status === 413) {
      return "请求体或图片超过大小限制";
    }
    if (status === 429) {
      return "上传并发已满，请稍后重试";
    }
    if (status === 500) {
      return "服务端保存图片失败";
    }
    return `上传失败（HTTP ${status}）`;
  }

  async function uploadFiles(fileList) {
    const files = Array.from(fileList || []);
    if (files.length === 0) {
      return;
    }
    if (uploadBusy) {
      showError("正在上传图片，请稍候");
      return;
    }
    uploadBusy = true;
    clearError();
    uploadTrigger.disabled = true;
    let succeeded = 0;
    let failed = 0;
    const errors = [];

    try {
      for (let index = 0; index < files.length; index += 1) {
        const file = files[index];
        setStatus(`正在上传 ${index + 1}/${files.length}：${file.name}`);
        const validationError = validateFile(file);
        if (validationError) {
          failed += 1;
          errors.push(`${file.name}：${validationError}`);
          continue;
        }
        try {
          const response = await apiFetch("/api/v2/images", {
            method: "POST",
            headers: { "Content-Type": mimeForFile(file) },
            body: file,
          });
          if (response.status === 401 || response.status === 403) {
            if (await handleAuthStatus(response)) {
              return;
            }
          }
          if (!response.ok) {
            throw new Error(mapUploadError(response.status));
          }
          succeeded += 1;
        } catch (error) {
          failed += 1;
          errors.push(`${file.name}：${error instanceof Error ? error.message : "上传失败"}`);
        }
      }
      setStatus(`上传完成：成功 ${succeeded} 张${failed > 0 ? `，失败 ${failed} 张` : ""}`);
      if (errors.length > 0) {
        showError(errors.join("\n"));
      }
      if (succeeded > 0) {
        page = 1;
        await loadImages();
      }
    } finally {
      uploadBusy = false;
      uploadTrigger.disabled = false;
    }
  }

  async function logout() {
    clearError();
    try {
      let response = await apiFetch("/api/session", { method: "DELETE" });
      if (response.status === 403) {
        const sessionResponse = await apiFetch("/api/session");
        if (sessionResponse.status === 401) {
          resetSession();
          showLoginPanel("");
          passwordInput.value = "";
          return;
        }
        if (sessionResponse.ok) {
          const info = await sessionResponse.json();
          if (typeof info.csrf_token === "string") {
            csrfToken = info.csrf_token;
          }
          response = await apiFetch("/api/session", { method: "DELETE" });
        }
      }
      if (response.status === 204 || response.status === 401) {
        resetSession();
        showLoginPanel("");
        passwordInput.value = "";
        return;
      }
      showError(`退出登录失败（HTTP ${response.status}），请重试。`);
    } catch (error) {
      showError(error instanceof Error ? error.message : "退出登录失败，请重试");
    }
  }

  loginForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    showLoginError("");
    const username = usernameInput.value.trim();
    const password = passwordInput.value;
    if (!username) {
      showLoginError("请输入账号。");
      return;
    }
    try {
      const response = await apiFetch("/api/session", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ username, password }),
      });
      if (response.status === 401) {
        showLoginError("账号或密码错误。");
        return;
      }
      if (response.status === 429) {
        showLoginError("登录失败次数过多，请稍后再试。");
        return;
      }
      if (!response.ok) {
        showLoginError(`登录失败（HTTP ${response.status}）`);
        return;
      }
      const info = await response.json();
      updateSession(info);
      passwordInput.value = "";
      if (mustChangePassword) {
        showPasswordPanel(true);
      } else {
        showManagerPanel();
        setStatus("");
        await loadImages();
      }
    } catch (error) {
      showLoginError(error instanceof Error ? error.message : "登录失败");
    }
  });

  passwordForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    showPasswordError("");
    const forced = mustChangePassword;
    const currentPassword = forced ? "" : currentPasswordInput.value;
    const newPassword = newPasswordInput.value;
    const confirmPassword = confirmPasswordInput.value;
    const length = Array.from(newPassword).length;
    if (length < MIN_PASSWORD_CHARS || length > MAX_PASSWORD_CHARS) {
      showPasswordError("新密码长度必须在 8–128 个字符之间。");
      return;
    }
    if (newPassword !== confirmPassword) {
      showPasswordError("两次输入的新密码不一致。");
      return;
    }
    try {
      const response = await apiFetch("/api/session/password", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          current_password: currentPassword,
          new_password: newPassword,
        }),
      });
      if (response.status === 401) {
        resetSession();
        showLoginPanel("登录已失效，请重新登录。");
        return;
      }
      if (response.status === 400) {
        const code = await parseErrorCode(response);
        showPasswordError(
          code === "current_password_incorrect"
            ? "当前密码不正确。"
            : "新密码不符合要求（8–128 个字符，且不能与当前密码相同）。"
        );
        return;
      }
      if (response.status === 403) {
        showPasswordError("请求校验失败，请刷新页面后重试。");
        return;
      }
      if (!response.ok) {
        showPasswordError(`修改密码失败（HTTP ${response.status}）`);
        return;
      }
      const info = await response.json();
      updateSession(info);
      currentPasswordInput.value = "";
      newPasswordInput.value = "";
      confirmPasswordInput.value = "";
      showManagerPanel();
      setStatus("密码已更新");
      await loadImages();
    } catch (error) {
      showPasswordError(error instanceof Error ? error.message : "修改密码失败");
    }
  });

  apiKeysButton.addEventListener("click", () => {
    if (!apiKeysPanel.hidden) {
      return;
    }
    setStatus("");
    clearError();
    clearApiKeysError();
    showApiKeysPanel();
    loadApiKeys();
  });

  apiKeysBackButton.addEventListener("click", () => {
    clearCreatedApiKey();
    setApiKeysStatus("");
    clearApiKeysError();
    showManagerPanel();
    loadImages();
  });

  apiKeysRefreshButton.addEventListener("click", () => {
    clearApiKeysError();
    loadApiKeys();
  });

  apiKeyExpirySelect.addEventListener("change", () => {
    const custom = apiKeyExpirySelect.value === "custom";
    apiKeyCustomDaysField.hidden = !custom;
    if (custom) {
      apiKeyCustomDaysInput.focus();
    }
  });

  apiKeyCopyButton.addEventListener("click", async () => {
    const value = apiKeyCreatedValue.value;
    if (!value) {
      return;
    }
    try {
      await copyToClipboard(value);
      setApiKeysStatus("已复制 API Key。");
    } catch (error) {
      showApiKeysError(error instanceof Error ? error.message : "复制失败");
    }
  });

  apiKeyCreateForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    clearApiKeysError();
    setApiKeysStatus("");
    const name = apiKeyNameInput.value.trim();
    if (!name) {
      showApiKeysError("请输入 API Key 名称。");
      return;
    }
    const expiry = apiKeyExpirySelect.value;
    let expiresInDays = null;
    if (expiry === "custom") {
      const days = Number.parseInt(apiKeyCustomDaysInput.value, 10);
      if (!Number.isInteger(days) || days < 1 || days > 3650) {
        showApiKeysError("自定义天数必须是 1–3650 的整数。");
        return;
      }
      expiresInDays = days;
    } else if (expiry !== "never") {
      expiresInDays = Number.parseInt(expiry, 10);
    }
    apiKeyCreateSubmit.disabled = true;
    try {
      const response = await apiFetch("/api/v2/api-keys", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ name, expires_in_days: expiresInDays }),
      });
      if (await handleAuthStatus(response)) {
        return;
      }
      if (response.status === 400) {
        showApiKeysError("名称或有效期不合法。");
        return;
      }
      if (!response.ok) {
        throw new Error(`创建 API Key 失败（HTTP ${response.status}）`);
      }
      const data = await response.json();
      const createdKey = typeof data.key === "string" ? data.key : "";
      apiKeyCreatedValue.value = createdKey;
      apiKeyCreated.hidden = !createdKey;
      apiKeyNameInput.value = "";
      apiKeyExpirySelect.value = "90";
      apiKeyCustomDaysField.hidden = true;
      apiKeyCustomDaysInput.value = "30";
      setApiKeysStatus("API Key 创建成功，请立即复制保存。");
      await loadApiKeys();
    } catch (error) {
      showApiKeysError(error instanceof Error ? error.message : "创建 API Key 失败");
    } finally {
      apiKeyCreateSubmit.disabled = false;
    }
  });

  logoutButton.addEventListener("click", logout);

  refreshButton.addEventListener("click", () => {
    if (!apiKeysPanel.hidden) {
      clearApiKeysError();
      loadApiKeys();
      return;
    }
    setStatus("");
    loadImages();
  });

  changePasswordButton.addEventListener("click", () => {
    showPasswordPanel(false);
  });

  passwordCancelButton.addEventListener("click", () => {
    showPasswordError("");
    showManagerPanel();
  });

  searchInput.addEventListener("input", () => {
    if (searchTimer) {
      clearTimeout(searchTimer);
    }
    searchTimer = setTimeout(() => {
      query = searchInput.value.trim();
      page = 1;
      loadImages();
    }, 250);
  });

  prevPageButton.addEventListener("click", () => {
    if (page > 1) {
      page -= 1;
      loadImages();
    }
  });

  nextPageButton.addEventListener("click", () => {
    if (page < Math.max(1, totalPages)) {
      page += 1;
      loadImages();
    }
  });

  pageSizeSelect.addEventListener("change", () => {
    const parsed = Number.parseInt(pageSizeSelect.value, 10);
    pageSize = [24, 48, 96].includes(parsed) ? parsed : 24;
    page = 1;
    loadImages();
  });

  uploadTrigger.addEventListener("click", () => {
    uploadInput.click();
  });

  uploadInput.addEventListener("change", () => {
    const files = Array.from(uploadInput.files || []);
    uploadInput.value = "";
    uploadFiles(files);
  });

  dropZone.addEventListener("click", () => {
    uploadInput.click();
  });

  dropZone.addEventListener("keydown", (event) => {
    if (event.key === "Enter" || event.key === " ") {
      event.preventDefault();
      uploadInput.click();
    }
  });

  for (const eventName of ["dragenter", "dragover"]) {
    dropZone.addEventListener(eventName, (event) => {
      event.preventDefault();
      event.stopPropagation();
      dropZone.classList.add("drag-active");
    });
  }

  for (const eventName of ["dragleave", "drop"]) {
    dropZone.addEventListener(eventName, (event) => {
      event.preventDefault();
      event.stopPropagation();
      dropZone.classList.remove("drag-active");
    });
  }

  dropZone.addEventListener("drop", (event) => {
    const files = event.dataTransfer ? event.dataTransfer.files : null;
    uploadFiles(files);
  });

  resetSession();
  loadSession();
})();
