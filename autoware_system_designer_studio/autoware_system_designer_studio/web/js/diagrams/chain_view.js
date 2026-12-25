// Chains View Module
// One view over the trigger relations of a system, which draws what is asked
// about instead of everything at once. With no chain chosen it shows the
// overview: the logic diagram at its components level, a vertex per component
// and a link per pair of them; a system small enough to read whole opens on
// all its events instead. With a chain or a fragment chosen it draws that
// piece alone, in one of two readings. Logic is the logic diagram limited to
// the events of the piece, with every gate and queue. Time is the sequence
// diagram of the chain on its time axis; a fragment, which no clock paces,
// has no such reading. The two readings are the modules of those diagrams,
// each on a canvas of its own with its controls under the head this module
// keeps: what is drawn, the switch between the readings and the findings of
// the piece, each leading to the event it is about. A selection on the
// overview is reported as the nodes it covers, which narrows the chain list.
// The mode's measurement, where it has one, tells the list and the head the
// rate the clocks of each chain ran at.

(function () {
  const SD = window.SD;

  // Folder of this script: the modules of the two readings lie beside it.
  const BASE = document.currentScript?.src.replace(/[^/]*$/, "") || "";
  const READINGS = {
    logic: { label: "Logic", type: "logic_diagram" },
    time: { label: "Time", type: "sequence_diagram" },
  };

  // Linked events above which a system opens on its overview; one below is
  // read whole.
  const OVERVIEW_ABOVE = 300;
  // Events above which a piece opens on its process events, the ports folded
  // into the links between them; one below shows every event.
  const PROCESS_ABOVE = 80;

  const count = (n, noun) => `${n} ${noun}${n === 1 ? "" : "s"}`;

  class ChainViewModule extends DiagramBase {
    constructor(container, options = {}) {
      super(container, options);
      this.graph = new EventGraph();
      this.model = null;
      this.measured = null; // the mode's measurement, see latency_source.js
      this.chainKey = options.chain || "";
      this.reading = READINGS[options.reading] ? options.reading : "logic";
      this.child = null;
      this.childReading = null;
      // The event a finding leads to, held until its reading has drawn.
      this.pendingEventId = null;
      // What the host last set on the module, for the reading shown next.
      this.measuring = null;
      this.debugLevel = undefined;

      this.head = document.createElement("div");
      this.head.className = "chain-head";
      // The controls of the reading shown fold away under the head: the
      // chain list beside them is what the view is driven by.
      this.childSlot = document.createElement("div");
      this.childSlot.className = "chain-controls";
      const drawing = document.createElement("details");
      drawing.className = "chain-drawing";
      const summary = document.createElement("summary");
      summary.textContent = "Drawing";
      drawing.append(summary, this.childSlot);
      const controls = document.createElement("div");
      controls.className = "chain-view-controls";
      controls.append(this.head, drawing);
      this.mountControls(controls);

      // Settles once the first drawing is on the canvas.
      this.ready = this.init();
    }

    async init() {
      try {
        this.graph.build(await this.loadModeData(this.options.mode));
        this.model = new ChainModel(this.graph);
        this.measured = await this.loadMeasurement();
        this.reportChains();
        await Promise.all(
          Object.values(READINGS).map(({ type }) =>
            DiagramBase.loadScript(`${BASE}${type}.js`),
          ),
        );
        await this.show();
      } catch (error) {
        console.error("Error loading chains view:", error);
        this.showError(`Error loading chains view: ${error.message}`);
      }
    }

    // The mode's measurement, null where the mode has none or it does not
    // load: the chains are then listed from the design alone.
    async loadMeasurement(fresh = false) {
      const modes = this.options.latencyModes;
      if (
        !window.LatencySource ||
        (modes && !modes.includes(this.options.mode))
      )
        return null;
      try {
        return await window.LatencySource.loadBundled(
          this.options.mode,
          this.options.dataBase,
          { fresh },
        );
      } catch (error) {
        console.warn("chains view measurement:", error);
        return null;
      }
    }

    // Hands the chain list the chains and what the measurement saw of each.
    reportChains() {
      this.options.onChains?.(this.model, (piece) =>
        this.model.run(piece, this.measured),
      );
    }

    // ── What is drawn ───────────────────────────────────────────────────────────

    // The piece the stored key names, null for the overview.
    get piece() {
      return this.model?.resolve(this.chainKey) || null;
    }

    // The reading a piece is drawn in: the chosen one where the piece has it.
    readingOf(piece) {
      return this.reading === "time" && piece?.kind === "chain"
        ? "time"
        : "logic";
    }

    // Draws the piece of `key` in `reading`, the overview with no key.
    async setChain(key, reading) {
      this.chainKey = key || "";
      this.reading = READINGS[reading] ? reading : "logic";
      if (!this.model) return;
      await this.show();
    }

    async show() {
      const piece = this.piece;
      // A key no piece of this mode answers to is dropped from the store.
      if (this.chainKey && !piece) {
        this.chainKey = "";
        this.options.onChain?.("");
      }
      const reading = this.readingOf(piece);
      this.renderHead(piece, reading);
      if (!piece) this.options.onChainFilter?.(null);

      const scope = piece && {
        kind: piece.kind,
        ids: piece.eventIds,
        context: piece.contextIds,
      };
      const level = piece
        ? piece.eventIds.size > PROCESS_ABOVE
          ? "process"
          : "events"
        : this.graph.activeIds.size > OVERVIEW_ABOVE
          ? "components"
          : "events";

      if (this.child && this.childReading === reading) {
        if (reading === "logic") await this.child.setScope(scope, level);
        else this.child.setChain(piece);
      } else {
        this.child?.destroy();
        // Each reading renders asynchronously on a canvas of its own: a
        // late render of the one replaced lands off the page.
        const canvas = document.createElement("div");
        canvas.className = "diagram-canvas";
        this.container.replaceChildren(canvas);
        const ModuleClass = SD.diagrams.get(READINGS[reading].type);
        this.childReading = reading;
        this.child = new ModuleClass(canvas, {
          ...this.options,
          controlsSlot: this.childSlot,
          rootPicker: false,
          scope,
          level,
          chain: piece,
          onTrace: (eventIds) => this.onTrace(eventIds),
        });
        const child = this.child;
        await child.ready;
        if (child !== this.child) return;
        child.setMeasuring?.(this.measuring);
        if (this.debugLevel !== undefined)
          child.setDebugLevel?.(this.debugLevel);
      }

      if (this.pendingEventId && reading === "logic") {
        const eventId = this.pendingEventId;
        this.pendingEventId = null;
        this.child.traceFrom(eventId);
        this.child.focusVertex(this.child.vertexOf.get(eventId));
      }
    }

    // A selection on the overview, as the nodes it covers: the chain list
    // narrows to the pieces through them. A selection within a piece stays
    // within it.
    onTrace(eventIds) {
      if (this.piece) return;
      if (!eventIds?.length) {
        this.options.onChainFilter?.(null);
        return;
      }
      const owners = new Set(
        eventIds.map((id) => this.graph.events.get(id)?.ownerId),
      );
      const components = new Set(
        [...owners].map((id) => this.graph.componentOf(id)?.name),
      );
      const label =
        owners.size === 1
          ? this.graph.instances.get([...owners][0])?.data.name
          : components.size === 1
            ? [...components][0]
            : `${owners.size} nodes`;
      this.options.onChainFilter?.({ owners, label: label || "the selection" });
    }

    // ── Head ────────────────────────────────────────────────────────────────────

    renderHead(piece, reading) {
      const text = (tag, className, content) => {
        const node = document.createElement(tag);
        node.className = className;
        node.textContent = content;
        return node;
      };
      const button = (label, title, onClick, active = false) => {
        const node = text("button", "logic-btn", label);
        node.type = "button";
        node.title = title;
        node.classList.toggle("active", active);
        node.addEventListener("click", onClick);
        return node;
      };
      this.head.replaceChildren();

      if (!piece) {
        const totals = this.model.summary();
        this.head.append(
          text("div", "chain-head-title", "Overview"),
          text(
            "div",
            "chain-head-meta",
            [
              count(totals.chains + totals.trivial, "chain"),
              count(totals.fragments, "unclocked fragment"),
              count(totals.events, "linked event"),
            ].join(" · "),
          ),
          text(
            "div",
            "chain-head-note",
            "Choose a chain in the list to draw it. A selection here narrows the list.",
          ),
        );
        return;
      }

      const rates = SD.activities.explore.chainList.rateSpan(piece.rates);
      const run = this.model.run(piece, this.measured);
      const ran = run
        ? `measured ${SD.activities.explore.chainList.rateSpan([...new Set(run.rates)])}`
        : "";
      const meta = [
        piece.kind === "fragment" ? "no clock" : rates,
        ran,
        count(piece.ownerIds.size, "node"),
        count(piece.eventIds.size, "event"),
      ].filter(Boolean);
      const readings = text("div", "logic-toolbar-row", "");
      readings.appendChild(text("span", "logic-toolbar-label", "Reading"));
      Object.entries(READINGS).forEach(([name, { label }]) => {
        const timeless = name === "time" && piece.kind !== "chain";
        const node = button(
          label,
          timeless
            ? "No clock paces a fragment, so it has no time to draw"
            : name === "time"
              ? "The chain on its time axis"
              : "The events, gates and queues of the piece",
          () => this.options.onReading?.(name),
          name === reading,
        );
        node.disabled = timeless;
        readings.appendChild(node);
      });
      this.head.append(
        text("div", "chain-head-title", piece.title),
        text("div", "chain-head-meta", meta.join(" · ")),
        readings,
      );

      if (!piece.findings.length) return;
      const findings = text("div", "chain-findings", "");
      piece.findings.forEach((finding) => {
        const event = this.graph.events.get(finding.eventId);
        const row = button(
          `${finding.kind} · ${event?.name || finding.eventId}`,
          `${ChainModel.FINDINGS[finding.kind]}\n` +
            `${this.graph.ownerOf(finding.eventId)?.path || ""}:${event?.name || ""}`,
          () => this.showEvent(finding.eventId),
        );
        row.classList.add("chain-finding");
        findings.appendChild(row);
      });
      this.head.appendChild(findings);
    }

    // Selects an event of the piece on its logic reading, which is opened first
    // where the time reading is shown.
    showEvent(eventId) {
      if (this.childReading === "logic") {
        this.child.traceFrom(eventId);
        this.child.focusVertex(this.child.vertexOf.get(eventId));
        return;
      }
      this.pendingEventId = eventId;
      this.options.onReading?.("logic");
    }

    // ── Host interface, passed on to the reading shown ───────────────────────────

    // Selects the entity drawn with `id`; false where the reading draws none.
    focusEntity(id) {
      return this.child?.focusEntity?.(id) ?? false;
    }

    clearSelection() {
      this.child?.clearSelection?.();
    }

    updateTheme() {
      this.child?.updateTheme?.();
    }

    setMeasuring(label) {
      this.measuring = label;
      this.child?.setMeasuring?.(label);
    }

    setDebugLevel(level) {
      this.debugLevel = level;
      this.child?.setDebugLevel?.(level);
    }

    async reloadMeasurement() {
      this.measured = await this.loadMeasurement(true);
      if (this.model) {
        this.reportChains();
        this.renderHead(this.piece, this.childReading);
      }
      await this.child?.reloadMeasurement?.();
    }

    exportImage(format) {
      return this.child.exportImage(format);
    }

    destroy() {
      this.child?.destroy();
      this.child = null;
      this.options.onChains?.(null);
      super.destroy();
    }
  }

  window.ChainViewModule = ChainViewModule;
  SD.diagrams.register("chain_view", ChainViewModule);
})();
