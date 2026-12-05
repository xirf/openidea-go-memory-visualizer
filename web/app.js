(() => {
  const PALETTE = [
    "var(--f0)",
    "var(--f1)",
    "var(--f2)",
    "var(--f3)",
    "var(--f4)",
    "var(--f5)",
    "var(--f6)",
    "var(--f7)",
  ];

  const state = {
    tab: "inspector",
    settings: {
      enabled: true,
      architecture: "amd64",
      strategy: "balanced-gc",
      showMemoryMap: true,
      showCacheLineWarnings: true,
    },
    file: null,
    selectedStruct: null,
    mapMode: "before", // before | after | split | ascii
    scaleCount: 1000000,
    hoveredFieldIdx: null,
    compareRows: null,
    workspaceEntries: null,
    wsFilter: "all",
    wsQuery: "",
  };

  const $ = (id) => document.getElementById(id);

  function post(op, extra = {}) {
    if (window.openidea && typeof window.openidea.postMessage === "function") {
      window.openidea.postMessage(JSON.stringify({ op, ...extra }));
    }
  }

  function esc(str) {
    return String(str ?? "")
      .replace(/&/g, "&amp;")
      .replace(/</g, "&lt;")
      .replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;");
  }

  function fmtBytes(bytes) {
    if (bytes >= 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
    if (bytes >= 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(2)} MB`;
    if (bytes >= 1024) return `${(bytes / 1024).toFixed(1)} KB`;
    return `${bytes} B`;
  }

  function currentStruct() {
    if (!state.file || !state.file.structs || state.file.structs.length === 0) return null;
    return (
      state.file.structs.find((s) => s.name === state.selectedStruct) || state.file.structs[0]
    );
  }

  function colorForField(index) {
    return PALETTE[index % PALETTE.length];
  }

  function switchTab(tab) {
    state.tab = tab;
    document.querySelectorAll(".tab").forEach((el) => {
      const active = el.dataset.tab === tab;
      el.classList.toggle("active", active);
      el.setAttribute("aria-selected", active ? "true" : "false");
    });
    $("panel-inspector").classList.toggle("hidden", tab !== "inspector");
    $("panel-compare").classList.toggle("hidden", tab !== "compare");
    $("panel-workspace").classList.toggle("hidden", tab !== "workspace");

    if (tab === "compare") {
      const st = currentStruct();
      if (st) post("compareArch", { name: st.name });
      renderCompare();
    }
  }

  function render() {
    renderTopbar();
    renderInspector();
    if (state.tab === "compare") renderCompare();
    if (state.tab === "workspace") renderWorkspace();
  }

  function renderTopbar() {
    const { enabled, architecture, showMemoryMap, strategy } = state.settings;
    $("arch-select").value = architecture || "amd64";

    const btnEnabled = $("btn-toggle-enabled");
    btnEnabled.classList.toggle("active", !!enabled);
    btnEnabled.setAttribute("aria-pressed", enabled ? "true" : "false");

    const btnMap = $("btn-toggle-map");
    btnMap.classList.toggle("active", !!showMemoryMap);
    btnMap.setAttribute("aria-pressed", showMemoryMap ? "true" : "false");

    $("disabled-banner").classList.toggle("hidden", !!enabled);

    document.querySelectorAll("#strategy-group .seg").forEach((b) => {
      b.classList.toggle("active", b.dataset.strategy === strategy);
    });
  }

  function renderInspector() {
    const file = state.file;
    const hasStructs = !!(file && file.structs && file.structs.length > 0);
    $("inspector-empty").classList.toggle("hidden", hasStructs);
    $("inspector-content").classList.toggle("hidden", !hasStructs);

    if (!hasStructs) {
      if (file && file.path) {
        $("empty-title").textContent = `No structs found in ${file.name}`;
        $("empty-sub").textContent = "Add a Go `type Foo struct { ... }` declaration or scan the workspace.";
      } else {
        $("empty-title").textContent = "Open a Go (.go) file to inspect structs";
        $("empty-sub").textContent =
          "View byte offsets, compiler padding, 64B cache lines, Go heap size classes, and GC pointer scan spans.";
      }
      return;
    }

    const st = currentStruct();
    state.selectedStruct = st.name;

    const totalSaved = file.structs.reduce((acc, s) => acc + s.optimization.bytesSaved, 0);
    $("file-label").textContent = `${file.name} (${file.structs.length})`;
    const btnOptAll = $("btn-optimize-all");
    btnOptAll.classList.toggle("hidden", totalSaved === 0 || file.structs.length < 2);
    btnOptAll.textContent = `Optimize All (-${totalSaved}B)`;

    // Struct list
    $("struct-list").innerHTML = file.structs
      .map((s) => {
        const active = s.name === st.name ? "active" : "";
        let pill = `<span class="pill pill-ok">Optimal</span>`;
        if (s.optimization.bytesSaved > 0) {
          pill = `<span class="pill pill-save">-${s.optimization.bytesSaved}B</span>`;
        } else if (s.optimization.gcBytesSaved > 0) {
          pill = `<span class="pill pill-gc">-${s.optimization.gcBytesSaved}B GC</span>`;
        }
        return `
          <div class="struct-row ${active}" data-struct="${esc(s.name)}" data-line="${s.line}">
            <div class="struct-row-left">
              <span class="struct-badge-s">S</span>
              <span class="struct-name">${esc(s.name)}</span>
            </div>
            <div class="struct-row-right">
              <span class="struct-size">${s.totalSize}B · ${s.packScorePct}%</span>
              ${pill}
            </div>
          </div>`;
      })
      .join("");

    // KPI Cards
    const opt = st.optimization;
    const sizeText =
      opt.bytesSaved > 0 ? `${st.totalSize} B → ${opt.optimizedSize} B` : `${st.totalSize} B`;
    const heapText =
      opt.optimizedHeapSizeClass < st.heapSizeClass
        ? `Heap class: ${st.heapSizeClass}B → ${opt.optimizedHeapSizeClass}B`
        : `Heap class: ${st.heapSizeClass}B · align ${st.alignment}B`;
    const padPct = st.totalSize > 0 ? Math.round((st.totalPadding * 100) / st.totalSize) : 0;
    const gcText =
      opt.gcBytesSaved > 0
        ? `${st.gcPtrBytes} B → ${opt.optimizedGcPtrBytes} B`
        : `${st.gcPtrBytes} B`;

    $("kpi-grid").innerHTML = `
      <div class="kpi-card">
        <span class="kpi-label">Size</span>
        <span class="kpi-value">${sizeText}</span>
        <span class="kpi-sub">${heapText}</span>
      </div>
      <div class="kpi-card">
        <span class="kpi-label">Padding Waste</span>
        <span class="kpi-value">${st.totalPadding} B (${padPct}%)</span>
        <span class="kpi-sub">${st.cacheLines} × 64B cache line${st.cacheLines === 1 ? "" : "s"}${
      st.hasFalseSharingRisk ? " · sync risk" : ""
    }</span>
      </div>
      <div class="kpi-card">
        <span class="kpi-label">Pack Score</span>
        <span class="kpi-value">${st.packScorePct}%${
      opt.optimizedPackScorePct > st.packScorePct ? ` → ${opt.optimizedPackScorePct}%` : ""
    }</span>
        <div class="progress-track"><div class="progress-fill" style="width:${st.packScorePct}%"></div></div>
      </div>
      <div class="kpi-card">
        <span class="kpi-label">GC Scan (ptrdata)</span>
        <span class="kpi-value">${gcText}</span>
        <span class="kpi-sub">${
          st.gcPtrBytes === 0
            ? "Pointer-free (noscan)"
            : opt.gcBytesSaved > 0
            ? `Saves ${opt.gcBytesSaved}B GC scan`
            : "Compact GC prefix"
        }</span>
      </div>`;

    // Memory map toggle
    const showMap = !!state.settings.showMemoryMap;
    $("memory-map-section").classList.toggle("hidden", !showMap);
    $("map-hidden-bar").classList.toggle("hidden", showMap);
    if (showMap) {
      renderMemoryMap(st);
    }

    // Optimize buttons
    const optBtn = $("btn-optimize-struct");
    if (opt.bytesSaved > 0) {
      optBtn.disabled = false;
      optBtn.textContent = `Optimize Layout (Save ${opt.bytesSaved} B)`;
    } else if (opt.gcBytesSaved > 0) {
      optBtn.disabled = false;
      optBtn.textContent = `Optimize GC Scan (-${opt.gcBytesSaved} B)`;
    } else {
      optBtn.disabled = true;
      optBtn.textContent = "Already Optimal";
    }
    $("btn-preview-diff").disabled = opt.isOptimal;

    // Field Breakdown Table
    $("field-breakdown-meta").textContent = `${st.fields.length} field${
      st.fields.length === 1 ? "" : "s"
    }`;
    $("fields-tbody").innerHTML = st.fields
      .map((f) => {
        const flags = [];
        if (f.isPointerBearing) flags.push(`<span class="pill pill-gc">ptr</span>`);
        if (f.straddlesCacheLine) flags.push(`<span class="pill pill-warn">CL</span>`);
        if (st.hasTrailingZeroSizedTrap && f.index === st.fields.length - 1) {
          flags.push(`<span class="pill pill-danger">0B trap</span>`);
        }
        if (f.isEmbedded) flags.push(`<span class="pill pill-ok">emb</span>`);
        const padCell =
          f.paddingAfter > 0
            ? `<span class="pill pill-warn">+${f.paddingAfter}B</span>`
            : `<span style="color:var(--openidea-fg-muted)">0</span>`;

        return `
          <tr data-field-idx="${f.index}" data-line="${f.line}">
            <td><span class="swatch" style="background:${colorForField(f.index)}"></span></td>
            <td class="mono">${esc(f.name)}</td>
            <td class="mono type-cell" title="${esc(f.typeName)}">${esc(f.typeName)}</td>
            <td class="num">${f.offset}..${f.offset + f.size}</td>
            <td class="num">${f.size}B</td>
            <td class="num">${f.alignment}B</td>
            <td class="num">${padCell}</td>
            <td>${flags.join(" ")}</td>
          </tr>`;
      })
      .join("");

    // Scale Impact
    renderScaleImpact(st);
  }

  function renderMemoryMap(st) {
    document.querySelectorAll("#map-mode-group .seg").forEach((b) => {
      b.classList.toggle("active", b.dataset.mode === state.mapMode);
    });

    const container = $("memory-map-body");
    const asciiBundle = (state.file && state.file.asciiMaps && state.file.asciiMaps[st.name]) || {};

    if (state.mapMode === "ascii") {
      const before = asciiBundle.before || "";
      const after =
        !st.optimization.isOptimal && asciiBundle.after ? `\n\n${asciiBundle.after}` : "";
      container.innerHTML = `<pre class="ascii-pre">${esc(before + after)}</pre>`;
      return;
    }

    const wordWidth = state.settings.architecture === "386" || state.settings.architecture === "arm" ? 4 : 8;

    if (state.mapMode === "split") {
      container.innerHTML = `
        <div class="map-split">
          <div>
            <div class="map-pane-title"><span>Before</span><span>${st.totalSize} B · ${st.packScorePct}%</span></div>
            ${buildByteGridHtml(st.totalSize, st.fields, wordWidth)}
          </div>
          <div>
            <div class="map-pane-title"><span>After</span><span>${st.optimization.optimizedSize} B · ${st.optimization.optimizedPackScorePct}%</span></div>
            ${buildByteGridHtml(st.optimization.optimizedSize, st.optimization.optimizedFields, wordWidth)}
          </div>
        </div>`;
      return;
    }

    if (state.mapMode === "after") {
      container.innerHTML = buildByteGridHtml(
        st.optimization.optimizedSize,
        st.optimization.optimizedFields,
        wordWidth
      );
    } else {
      container.innerHTML = buildByteGridHtml(st.totalSize, st.fields, wordWidth);
    }
  }

  function buildByteGridHtml(totalSize, fields, cols) {
    if (!totalSize) {
      return `<div class="hover-readout" style="border:none">Empty struct (0 B)</div>`;
    }
    const byteOwner = new Array(totalSize).fill(null);
    for (const f of fields) {
      for (let b = f.offset; b < Math.min(f.offset + f.size, totalSize); b++) {
        byteOwner[b] = f;
      }
    }

    let html = `<div class="byte-grid" style="--cols:${cols}">`;
    for (let rowOffset = 0; rowOffset < totalSize; rowOffset += cols) {
      if (rowOffset > 0 && rowOffset % 64 === 0) {
        html += `<div class="cache-line-divider">64B Cache Line #${rowOffset / 64}</div>`;
      }
      const hex = `0x${rowOffset.toString(16).padStart(2, "0")}`;
      html += `<div class="byte-row"><span class="byte-offset">${hex}</span>`;
      for (let c = 0; c < cols; c++) {
        const b = rowOffset + c;
        if (b >= totalSize) {
          html += `<span></span>`;
          continue;
        }
        const owner = byteOwner[b];
        if (!owner) {
          html += `<span class="byte-cell padding-byte" data-byte="${b}" title="Byte ${b}: compiler padding">·</span>`;
        } else {
          const isStart = b === owner.offset;
          const label = isStart ? esc(owner.name.slice(0, 2)) : "";
          const ptrCls = isStart && owner.isPointerBearing ? " is-ptr" : "";
          html += `<span class="byte-cell field-byte${ptrCls}" data-field-idx="${owner.index}" data-byte="${b}" style="background:${colorForField(
            owner.index
          )}" title="${esc(owner.name)} (${esc(owner.typeName)}) · byte ${b}">${label}</span>`;
        }
      }
      html += `</div>`;
    }
    html += `</div>`;
    return html;
  }

  function applyHoverHighlight(fieldIdx) {
    state.hoveredFieldIdx = fieldIdx;
    document.querySelectorAll(".byte-cell").forEach((el) => {
      const idx = el.dataset.fieldIdx !== undefined ? Number(el.dataset.fieldIdx) : null;
      el.classList.toggle("highlighted", fieldIdx !== null && idx === fieldIdx);
      el.classList.toggle("dimmed", fieldIdx !== null && idx !== fieldIdx);
    });
    document.querySelectorAll("#fields-tbody tr").forEach((tr) => {
      const idx = Number(tr.dataset.fieldIdx);
      tr.classList.toggle("highlighted", fieldIdx !== null && idx === fieldIdx);
    });

    const st = currentStruct();
    const readout = $("map-hover-readout");
    if (fieldIdx === null || !st) {
      readout.textContent = "Hover a byte cell or field row to inspect offsets & cache lines.";
      return;
    }
    const f = st.fields.find((x) => x.index === fieldIdx);
    if (f) {
      readout.textContent = `0x${f.offset.toString(16).padStart(2, "0")}..0x${(f.offset + f.size)
        .toString(16)
        .padStart(2, "0")} · ${f.name} (${f.typeName}) · ${f.size}B · align ${f.alignment}B · CL #${
        f.cacheLineStart
      }${f.isPointerBearing ? " · GC ptr" : ""}`;
    }
  }

  function renderScaleImpact(st) {
    const n = state.scaleCount;
    const before = n * st.totalSize;
    const after = n * st.optimization.optimizedSize;
    const saved = before - after;
    const label = n >= 1000000 ? `${n / 1000000}M` : `${n / 1000}K`;
    if (saved > 0) {
      $("scale-readout").innerHTML =
        `<b>${label}</b> elements: <span class="mono">${fmtBytes(before)}</span> → <span class="mono">${fmtBytes(
          after
        )}</span> (<span class="pill pill-save">-${fmtBytes(saved)}</span>)`;
    } else {
      $("scale-readout").innerHTML =
        `<b>${label}</b> elements: <span class="mono">${fmtBytes(before)}</span> (already compact)`;
    }
  }

  function renderCompare() {
    const st = currentStruct();
    const rows = state.compareRows;
    const hasData = !!(st && rows && rows.length > 0);
    $("compare-empty").classList.toggle("hidden", hasData);
    $("compare-content").classList.toggle("hidden", !hasData);
    if (!hasData) return;

    $("compare-title").textContent = `Cross-Architecture Layout — ${st.name}`;
    $("compare-tbody").innerHTML = rows
      .map(
        (r) => `
        <tr>
          <td class="mono"><b>${esc(r.arch)}</b></td>
          <td class="num">${r.pointerSize}B</td>
          <td class="num">${r.totalSize}B</td>
          <td class="num">${r.totalPadding}B</td>
          <td class="num">${r.optimizedSize}B</td>
          <td class="num">${
            r.bytesSaved > 0 ? `<span class="pill pill-save">-${r.bytesSaved}B</span>` : "0"
          }</td>
          <td class="num">${r.packScorePct}%</td>
          <td class="num">${r.gcPtrBytes}B</td>
          <td class="num">${r.cacheLines}</td>
        </tr>`
      )
      .join("");

    const maxBytes = Math.max(...rows.map((r) => r.totalSize), 1);
    $("compare-bars").innerHTML = rows
      .map((r) => {
        const origW = (r.totalSize * 100) / maxBytes;
        const optW = (r.optimizedSize * 100) / maxBytes;
        return `
          <div class="bar-row">
            <span class="mono">${esc(r.arch)}</span>
            <div class="bar-track">
              <div class="bar-orig" style="width:${origW}%"></div>
              <div class="bar-opt" style="width:${optW}%"></div>
            </div>
            <span class="num">${r.optimizedSize}/${r.totalSize}B</span>
          </div>`;
      })
      .join("");
  }

  function renderWorkspace() {
    const entries = state.workspaceEntries;
    if (!entries) return;

    const q = state.wsQuery.trim().toLowerCase();
    const filtered = entries.filter((e) => {
      if (state.wsFilter === "optimizable" && e.bytesSaved === 0 && e.gcBytesSaved === 0) return false;
      if (state.wsFilter === "cacheline" && e.cacheLines <= 1) return false;
      if (q) {
        return (
          e.structName.toLowerCase().includes(q) || e.relativePath.toLowerCase().includes(q)
        );
      }
      return true;
    });

    const totalSaved = entries.reduce((a, e) => a + e.bytesSaved, 0);
    const optimizableCount = entries.filter((e) => e.bytesSaved > 0).length;
    $("ws-summary").innerHTML = `Scanned <b>${entries.length}</b> structs · <b>${optimizableCount}</b> optimizable · <b>${totalSaved} B</b> total saveable`;

    $("ws-tbody").innerHTML = filtered
      .slice(0, 250)
      .map(
        (e) => `
        <tr data-path="${esc(e.path)}" data-line="${e.line}">
          <td class="mono"><b>${esc(e.structName)}</b></td>
          <td class="type-cell" title="${esc(e.relativePath)}:${e.line + 1}">${esc(
          e.relativePath
        )}:${e.line + 1}</td>
          <td class="num">${e.totalSize}B</td>
          <td class="num">${e.optimizedSize}B</td>
          <td class="num">${
            e.bytesSaved > 0
              ? `<span class="pill pill-save">-${e.bytesSaved}B</span>`
              : e.gcBytesSaved > 0
              ? `<span class="pill pill-gc">-${e.gcBytesSaved}B GC</span>`
              : "0"
          }</td>
          <td class="num">${e.packScorePct}%</td>
          <td class="num">${e.cacheLines}</td>
        </tr>`
      )
      .join("");
  }

  // Native <select> popups can't be themed, so mirror OpenIDEA's ui/Select: a framed trigger
  // plus a listbox with a check. The hidden <select> keeps the value and fires "change", so
  // existing handlers and programmatic `.value =` writes keep working.
  const CHEVRON =
    '<svg class="combo-chevron" viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true"><path d="M4 6l4 4 4-4" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>';
  const CHECK =
    '<svg viewBox="0 0 16 16" width="12" height="12" fill="none" aria-hidden="true"><path d="M3.5 8.5l3 3 6-7" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round"/></svg>';

  function enhanceSelect(sel) {
    const valueProp = Object.getOwnPropertyDescriptor(HTMLSelectElement.prototype, "value");
    const trigger = document.createElement("button");
    trigger.type = "button";
    trigger.className = "combo";
    trigger.title = sel.title;
    trigger.setAttribute("aria-label", sel.title);
    trigger.setAttribute("aria-haspopup", "listbox");
    trigger.setAttribute("aria-expanded", "false");
    trigger.innerHTML = `<span class="combo-value"></span>${CHEVRON}`;
    const list = document.createElement("div");
    list.className = "combo-popup hidden";
    list.id = `${sel.id}-list`;
    list.setAttribute("role", "listbox");
    list.setAttribute("aria-label", sel.title);
    list.tabIndex = -1;
    trigger.setAttribute("aria-controls", list.id);
    sel.classList.add("hidden");
    sel.after(trigger);
    document.body.append(list);

    // The "" option ("Export…") is a placeholder label, not a choice.
    const items = () => [...sel.options].filter((o) => o.value !== "");
    let active = -1;
    const sync = () => {
      trigger.firstChild.textContent = sel.selectedOptions[0]?.text ?? "";
    };
    Object.defineProperty(sel, "value", {
      get: () => valueProp.get.call(sel),
      set: (v) => {
        valueProp.set.call(sel, v);
        sync();
      },
    });

    const setActive = (i) => {
      active = i;
      [...list.children].forEach((row, j) => row.classList.toggle("active", j === i));
      list.setAttribute("aria-activedescendant", `${list.id}-${i}`);
      list.children[i]?.scrollIntoView({ block: "nearest" });
    };

    function open() {
      list.innerHTML = "";
      items().forEach((o, i) => {
        const row = document.createElement("div");
        const selected = o.value === sel.value;
        row.id = `${list.id}-${i}`;
        row.className = "combo-option";
        row.setAttribute("role", "option");
        row.setAttribute("aria-selected", selected ? "true" : "false");
        row.innerHTML = `<span class="combo-check">${selected ? CHECK : ""}</span>`;
        row.append(o.text);
        row.addEventListener("mousedown", (e) => e.preventDefault());
        row.addEventListener("mousemove", () => active !== i && setActive(i));
        row.addEventListener("click", () => choose(i));
        list.append(row);
      });
      list.classList.remove("hidden");
      const r = trigger.getBoundingClientRect();
      list.style.minWidth = `${r.width}px`;
      const w = list.offsetWidth;
      const h = list.offsetHeight;
      list.style.left = `${Math.max(4, Math.min(r.left, innerWidth - w - 4))}px`;
      list.style.top = `${r.bottom + 2 + h > innerHeight && r.top - 2 - h > 0 ? r.top - 2 - h : r.bottom + 2}px`;
      trigger.setAttribute("aria-expanded", "true");
      setActive(Math.max(0, items().findIndex((o) => o.value === sel.value)));
      list.focus();
    }

    function close(refocus) {
      if (list.classList.contains("hidden")) return;
      list.classList.add("hidden");
      trigger.setAttribute("aria-expanded", "false");
      if (refocus) trigger.focus();
    }

    function choose(i) {
      const o = items()[i];
      close(true);
      if (!o || o.value === sel.value) return;
      sel.value = o.value;
      sel.dispatchEvent(new Event("change"));
    }

    // Keep focus in the open list so a click on the trigger toggles instead of blur-then-reopen.
    trigger.addEventListener("mousedown", (e) => e.preventDefault());
    trigger.addEventListener("click", () =>
      list.classList.contains("hidden") ? open() : close(true)
    );
    trigger.addEventListener("keydown", (e) => {
      if (["ArrowDown", "ArrowUp", "Enter", " "].includes(e.key)) {
        e.preventDefault();
        open();
      }
    });
    list.addEventListener("keydown", (e) => {
      const n = items().length;
      const moves = { ArrowDown: active + 1, ArrowUp: active - 1, Home: 0, End: n - 1 };
      if (e.key in moves) {
        e.preventDefault();
        setActive(Math.max(0, Math.min(n - 1, moves[e.key])));
      } else if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        choose(active);
      } else if (e.key === "Escape" || e.key === "Tab") {
        e.preventDefault();
        close(true);
      }
    });
    list.addEventListener("focusout", () => close(false));
    window.addEventListener("resize", () => close(false));
    document.addEventListener("scroll", (e) => e.target !== list && close(false), true);
    sync();
  }

  ["arch-select", "export-file-select", "export-ws-select"].forEach((id) => enhanceSelect($(id)));

  // Event Wiring
  document.querySelectorAll(".tab").forEach((el) => {
    el.addEventListener("click", () => switchTab(el.dataset.tab));
  });

  $("arch-select").addEventListener("change", (e) => {
    post("setArch", { arch: e.target.value });
  });

  $("btn-toggle-enabled").addEventListener("click", () => {
    post("toggleEnabled", { enabled: !state.settings.enabled });
  });

  $("btn-reenable").addEventListener("click", () => {
    post("toggleEnabled", { enabled: true });
  });

  $("btn-toggle-map").addEventListener("click", () => {
    post("toggleMemoryMap", { showMemoryMap: !state.settings.showMemoryMap });
  });

  $("btn-show-map-inline").addEventListener("click", () => {
    post("toggleMemoryMap", { showMemoryMap: true });
  });

  $("btn-refresh").addEventListener("click", () => post("refresh"));
  $("btn-empty-scan").addEventListener("click", () => {
    switchTab("workspace");
    post("scanWorkspace");
  });

  $("struct-list").addEventListener("click", (e) => {
    const row = e.target.closest(".struct-row");
    if (!row) return;
    state.selectedStruct = row.dataset.struct;
    renderInspector();
    post("jumpToLine", { line: Number(row.dataset.line) });
  });

  $("map-mode-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".seg");
    if (!btn) return;
    state.mapMode = btn.dataset.mode;
    const st = currentStruct();
    if (st) renderMemoryMap(st);
  });

  $("strategy-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".seg");
    if (!btn) return;
    post("setStrategy", { strategy: btn.dataset.strategy });
  });

  $("scale-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".seg");
    if (!btn) return;
    state.scaleCount = Number(btn.dataset.count);
    document.querySelectorAll("#scale-group .seg").forEach((b) => {
      b.classList.toggle("active", b === btn);
    });
    const st = currentStruct();
    if (st) renderScaleImpact(st);
  });

  $("btn-optimize-struct").addEventListener("click", () => {
    const st = currentStruct();
    if (st) post("optimizeStruct", { name: st.name });
  });

  $("btn-optimize-all").addEventListener("click", () => post("optimizeAll"));

  $("btn-preview-diff").addEventListener("click", () => {
    const st = currentStruct();
    if (st) post("previewDiff", { name: st.name });
  });

  $("btn-diff-file").addEventListener("click", () => post("previewDiff"));

  $("btn-copy-ascii").addEventListener("click", () => {
    const st = currentStruct();
    if (!st || !state.file || !state.file.asciiMaps) return;
    const maps = state.file.asciiMaps[st.name];
    if (!maps) return;
    const text =
      !st.optimization.isOptimal && maps.after ? `${maps.before}\n\n${maps.after}` : maps.before;
    post("copyAscii", { text });
  });

  $("export-file-select").addEventListener("change", (e) => {
    const fmt = e.target.value;
    e.target.value = "";
    if (fmt) post("exportReport", { scope: "file", format: fmt });
  });

  $("export-ws-select").addEventListener("change", (e) => {
    const fmt = e.target.value;
    e.target.value = "";
    if (fmt) post("exportReport", { scope: "workspace", format: fmt });
  });

  $("memory-map-body").addEventListener("mouseover", (e) => {
    const cell = e.target.closest(".byte-cell");
    if (!cell) return;
    const idx = cell.dataset.fieldIdx !== undefined ? Number(cell.dataset.fieldIdx) : null;
    applyHoverHighlight(idx);
  });

  $("memory-map-body").addEventListener("mouseleave", () => applyHoverHighlight(null));

  $("fields-tbody").addEventListener("mouseover", (e) => {
    const row = e.target.closest("tr");
    if (row) applyHoverHighlight(Number(row.dataset.fieldIdx));
  });

  $("fields-tbody").addEventListener("mouseleave", () => applyHoverHighlight(null));

  $("fields-tbody").addEventListener("click", (e) => {
    const row = e.target.closest("tr");
    if (row) post("jumpToLine", { line: Number(row.dataset.line) });
  });

  $("btn-scan-workspace").addEventListener("click", () => {
    $("ws-summary").textContent = "Scanning Go files in workspace…";
    post("scanWorkspace");
  });

  $("ws-search").addEventListener("input", (e) => {
    state.wsQuery = e.target.value;
    renderWorkspace();
  });

  $("ws-filter-group").addEventListener("click", (e) => {
    const btn = e.target.closest(".seg");
    if (!btn) return;
    state.wsFilter = btn.dataset.filter;
    document.querySelectorAll("#ws-filter-group .seg").forEach((b) => {
      b.classList.toggle("active", b === btn);
    });
    renderWorkspace();
  });

  $("ws-tbody").addEventListener("click", (e) => {
    const row = e.target.closest("tr");
    if (!row) return;
    post("jumpToLine", { path: row.dataset.path, line: Number(row.dataset.line) });
  });

  // Host message listener
  if (window.openidea && typeof window.openidea.onMessage === "function") {
    window.openidea.onMessage((raw) => {
      let msg;
      try {
        msg = JSON.parse(raw);
      } catch {
        return;
      }
      if (msg.op === "state") {
        state.settings = { ...state.settings, ...(msg.settings || {}) };
        state.file = msg.file || null;
        if (state.file && state.file.structs && state.file.structs.length > 0) {
          const exists = state.file.structs.some((s) => s.name === state.selectedStruct);
          if (!exists) state.selectedStruct = state.file.structs[0].name;
        } else {
          state.selectedStruct = null;
        }
        render();
        if (state.tab === "compare") {
          const st = currentStruct();
          if (st) post("compareArch", { name: st.name });
        }
      } else if (msg.op === "selectStruct") {
        state.selectedStruct = msg.name;
        renderInspector();
        if (state.tab === "compare") post("compareArch", { name: msg.name });
      } else if (msg.op === "tab") {
        switchTab(msg.tab);
      } else if (msg.op === "archCompareResult") {
        state.compareRows = msg.rows || [];
        renderCompare();
      } else if (msg.op === "workspaceResult") {
        state.workspaceEntries = msg.entries || [];
        renderWorkspace();
      } else if (msg.op === "exportReady") {
        if (window.openidea && typeof window.openidea.saveFile === "function") {
          window.openidea.saveFile({ name: msg.filename, data: msg.content });
        } else {
          post("copyAscii", { text: msg.content });
        }
      }
    });
  }

  post("ready");
})();
