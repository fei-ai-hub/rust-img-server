(() => {
  "use strict";

  const TOKEN_KEY = "img-server-token";
  const MAX_IMAGE_BYTES = 7 * 1024 * 1024;
  const ALLOWED_TYPES = new Set(["image/png", "image/webp", "image/jpeg", "image/gif"]);

  const tokenPanel = document.getElementById("token-panel");
  const managerPanel = document.getElementById("manager-panel");
  const sessionInfo = document.getElementById("session-info");
  const tokenForm = document.getElementById("token-form");
  const tokenInput = document.getElementById("token-input");
  const tokenError = document.getElementById("token-error");
  const refreshButton = document.getElementById("refresh-button");
  const logoutButton = document.getElementById("logout-button");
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

  let token = sessionStorage.getItem(TOKEN_KEY) || "";
  let images = [];
  let uploadBusy = false;
  let loading = false;

  function showTokenPanel(message) {
    tokenPanel.hidden = false;
    managerPanel.hidden = true;
    sessionInfo.hidden = true;
    tokenError.textContent = message || "";
    tokenError.hidden = !message;
  }

  function showManagerPanel() {
    tokenPanel.hidden = true;
    managerPanel.hidden = false;
    sessionInfo.hidden = false;
    tokenError.hidden = true;
  }

  function clearToken(message) {
    token = "";
    sessionStorage.removeItem(TOKEN_KEY);
    images = [];
    imageGrid.replaceChildren();
    imageCount.textContent = "";
    emptyState.hidden = true;
    loadingState.hidden = true;
    clearError();
    showTokenPanel(message || "");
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

  function encodeImageUri(path) {
    return "/uploads/" + path.split("/").map(encodeURIComponent).join("/");
  }

  function encodeApiPath(path) {
    return "/api/images/" + path.split("/").map(encodeURIComponent).join("/");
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

  async function apiFetch(url, options = {}) {
    const headers = new Headers(options.headers || {});
    headers.set("Authorization", `Bearer ${token}`);
    let response;
    try {
      response = await fetch(url, { ...options, headers });
    } catch (_error) {
      throw new Error("无法连接到服务，请检查网络后重试");
    }
    if (response.status === 401) {
      clearToken("令牌无效或已失效，请重新输入。");
      throw new Error("unauthorized");
    }
    return response;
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

  function createImageCard(item) {
    const card = document.createElement("article");
    card.className = "image-card";

    const thumbLink = document.createElement("a");
    thumbLink.className = "thumb-link";
    thumbLink.href = encodeImageUri(item.path);
    thumbLink.target = "_blank";
    thumbLink.rel = "noopener noreferrer";

    const image = document.createElement("img");
    image.src = encodeImageUri(item.path);
    image.alt = item.path;
    image.loading = "lazy";
    image.decoding = "async";
    thumbLink.appendChild(image);

    const body = document.createElement("div");
    body.className = "card-body";

    const path = document.createElement("div");
    path.className = "image-path";
    path.title = item.path;
    path.textContent = item.path;

    const meta = document.createElement("div");
    meta.className = "image-meta";
    meta.textContent = `${formatBytes(item.size)} · ${formatTime(item.modified)}`;

    const actions = document.createElement("div");
    actions.className = "card-actions";

    const copyButton = createButton("复制链接", "secondary", async () => {
      try {
        const absoluteUrl = new URL(encodeImageUri(item.path), window.location.origin).toString();
        await copyToClipboard(absoluteUrl);
        setStatus(`已复制链接：${absoluteUrl}`);
      } catch (error) {
        showError(error instanceof Error ? error.message : "复制失败");
      }
    });

    const deleteButton = createButton("删除", "danger", async () => {
      if (uploadBusy) {
        showError("正在上传图片，请等待上传完成后再删除");
        return;
      }
      if (!window.confirm(`确定删除这张图片？\n${item.path}`)) {
        return;
      }
      deleteButton.disabled = true;
      clearError();
      try {
        const response = await apiFetch(encodeApiPath(item.path), { method: "DELETE" });
        if (!response.ok) {
          throw new Error(`删除失败（HTTP ${response.status}）`);
        }
        images = images.filter((entry) => entry.path !== item.path);
        renderImages();
        setStatus(`已删除：${item.path}`);
      } catch (error) {
        if (error instanceof Error && error.message === "unauthorized") {
          return;
        }
        showError(error instanceof Error ? error.message : "删除失败");
        deleteButton.disabled = false;
      }
    });

    actions.append(copyButton, deleteButton);
    body.append(path, meta, actions);
    card.append(thumbLink, body);
    return card;
  }

  function renderImages() {
    const query = searchInput.value.trim().toLowerCase();
    const filtered = query
      ? images.filter((item) => item.path.toLowerCase().includes(query))
      : images;

    imageGrid.replaceChildren();
    for (const item of filtered) {
      imageGrid.appendChild(createImageCard(item));
    }

    imageCount.textContent = images.length === 0 ? "" : `显示 ${filtered.length} / ${images.length} 张`;
    loadingState.hidden = true;
    emptyState.hidden = filtered.length > 0;
    if (filtered.length === 0) {
      emptyMessage.textContent = images.length === 0 ? "还没有上传图片。" : "没有匹配的图片。";
    }
  }

  async function loadImages() {
    if (loading) {
      return;
    }
    loading = true;
    clearError();
    loadingState.hidden = false;
    emptyState.hidden = true;
    try {
      const response = await apiFetch("/api/images");
      if (!response.ok) {
        throw new Error(`加载图片列表失败（HTTP ${response.status}）`);
      }
      const data = await response.json();
      images = Array.isArray(data.items) ? data.items : [];
      renderImages();
    } catch (error) {
      if (error instanceof Error && error.message === "unauthorized") {
        return;
      }
      loadingState.hidden = true;
      showError(error instanceof Error ? error.message : "加载图片列表失败");
    } finally {
      loading = false;
    }
  }

  function validateFile(file) {
    if (!ALLOWED_TYPES.has(file.type)) {
      return "不支持的图片类型（仅支持 png/webp/jpg/jpeg/gif）";
    }
    if (file.size > MAX_IMAGE_BYTES) {
      return "图片大小超过 7 MiB 限制";
    }
    return "";
  }

  function readFileAsDataUrl(file) {
    return new Promise((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => resolve(reader.result);
      reader.onerror = () => reject(new Error("读取文件失败"));
      reader.readAsDataURL(file);
    });
  }

  function mapUploadError(status) {
    if (status === 400) {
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
          const dataUrl = await readFileAsDataUrl(file);
          const response = await apiFetch("/upload", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify({ base64_img: dataUrl }),
          });
          if (!response.ok) {
            throw new Error(mapUploadError(response.status));
          }
          succeeded += 1;
        } catch (error) {
          if (error instanceof Error && error.message === "unauthorized") {
            return;
          }
          failed += 1;
          errors.push(`${file.name}：${error instanceof Error ? error.message : "上传失败"}`);
        }
      }
      setStatus(`上传完成：成功 ${succeeded} 张${failed > 0 ? `，失败 ${failed} 张` : ""}`);
      if (errors.length > 0) {
        showError(errors.join("\n"));
      }
      if (succeeded > 0) {
        await loadImages();
      }
    } finally {
      uploadBusy = false;
      uploadTrigger.disabled = false;
    }
  }

  tokenForm.addEventListener("submit", async (event) => {
    event.preventDefault();
    const value = tokenInput.value.trim();
    if (!value) {
      tokenError.textContent = "请输入管理令牌。";
      tokenError.hidden = false;
      return;
    }
    token = value;
    sessionStorage.setItem(TOKEN_KEY, token);
    tokenInput.value = "";
    tokenError.hidden = true;
    showManagerPanel();
    setStatus("");
    await loadImages();
  });

  logoutButton.addEventListener("click", () => {
    clearToken("");
    setStatus("");
    showTokenPanel("");
  });

  refreshButton.addEventListener("click", () => {
    setStatus("");
    loadImages();
  });

  searchInput.addEventListener("input", renderImages);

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

  if (token) {
    showManagerPanel();
    loadImages();
  } else {
    showTokenPanel("");
  }
})();
