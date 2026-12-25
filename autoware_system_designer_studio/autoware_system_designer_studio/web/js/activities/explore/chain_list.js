// Explore: the chains of the mode as the list the Chains view is driven by.
// One row per chain, what a set of peer clock roots paces, and per fragment,
// a group of linked events no clock reaches, under the component each starts
// in. A row names its clock and rate, the nodes it runs through and what its
// design leaves unsound; a click draws it, as the store's `chain`, and the
// row above the list returns to the overview. The switches over the list
// choose the kinds listed: chains that leave their node, chains that stay in
// it, fragments; the filter keeps the rows whose name holds every word, and
// "findings" those with one. With a measurement of the mode a chain also
// shows the rate its clocks ran at, and counts as a finding once they did not
// keep the rate they declare. A selection on the overview narrows the list to
// the pieces running through it.
(function () {
  const SD = window.SD;
  const { element, section } = SD.widgets;
  const explore = (SD.activities.explore ||= {});

  // Kinds of rows, in the order of their switches, with what each is listed by default.
  const KINDS = [
    ["chain", "chains", true],
    ["trivial", "single-node", false],
    ["fragment", "unclocked", true],
  ];

  function kindOf(piece) {
    if (piece.kind === "fragment") return "fragment";
    return piece.trivial ? "trivial" : "chain";
  }

  function rateLabel(rate) {
    return rate === 0 ? "once" : `${Number(rate.toFixed(3))}Hz`;
  }

  // The declared rates of a piece's clocks as one span, "" for none.
  function rateSpan(rates) {
    if (!rates.length) return "";
    if (rates.length === 1) return rateLabel(rates[0]);
    return `${rateLabel(rates[0])}–${rateLabel(rates[rates.length - 1])}`;
  }

  // Peer clocks and events a short title names before it counts the rest.
  const NAMED = { peers: 3, events: 2 };

  // A title without the namespace its component already stands for: from the
  // braces of peer clocks on, else its last two segments. Of many peers the
  // first is named and the rest counted, and so are the events they run.
  function shortTitle(title) {
    const last = (path) => path.split("/").slice(-2).join("/");
    const open = title.indexOf("{");
    const close = title.indexOf("}", open);
    if (open < 0 || close < 0) return last(title);
    const peers = title.slice(open + 1, close).split(",");
    const rest = title.slice(close + 1);
    const colon = rest.lastIndexOf(":");
    const events = colon < 0 ? [] : rest.slice(colon + 1).split("|");
    const braced =
      peers.length > NAMED.peers
        ? `{${last(peers[0])} +${peers.length - 1}}`
        : `{${peers.join(",")}}`;
    const run =
      events.length > NAMED.events
        ? `${events[0]} +${events.length - 1}`
        : events.join("|");
    return `${braced}${colon < 0 ? rest : rest.slice(0, colon + 1)}${run}`;
  }

  function plural(count, noun) {
    return `${count} ${noun}${count === 1 ? "" : "s"}`;
  }

  // What a row shows of a piece; `run` is what a measurement saw of its
  // clocks, null without one.
  function rowOf(piece, run = null) {
    const kind = kindOf(piece);
    const ran = run ? rateSpan([...new Set(run.rates)]) : "";
    const strayed = run && run.state !== "kept";
    // The fragment's first finding says that it is one; the row already does.
    const findings =
      piece.kind === "fragment"
        ? piece.findings.length - 1
        : piece.findings.length;
    return {
      key: piece.key,
      kind,
      component: piece.component,
      title: shortTitle(piece.title),
      detail: piece.title,
      rate: rateSpan(piece.rates),
      nodes: piece.ownerIds.size,
      events: piece.eventIds.size,
      findings,
      measured: ran,
      status:
        kind === "fragment"
          ? "unclocked"
          : strayed
            ? "strayed"
            : findings
              ? "finding"
              : "sound",
      summary: [
        kind === "fragment"
          ? plural(piece.eventIds.size, "event")
          : plural(piece.ownerIds.size, "node"),
        kind === "fragment" ? "no clock reaches it" : "",
        findings ? plural(findings, "finding") : "",
        run?.state === "silent" ? "a clock did not run" : "",
        run?.state === "off" ? `ran at ${ran}` : "",
      ]
        .filter(Boolean)
        .join(" · "),
    };
  }

  // The rows to list, grouped by component in path order: `kinds` the set of
  // kinds listed, `text` the words a row's name must hold, `findings` whether
  // only rows with a finding stay, `owners` the nodes a piece must run
  // through, `runOf(piece)` what a measurement saw of a piece.
  function groupsOf(
    model,
    { kinds, text = "", findings = false, owners = null, runOf = null } = {},
  ) {
    const words = text.toLowerCase().split(/\s+/).filter(Boolean);
    const groups = new Map();
    [...model.chains, ...model.fragments].forEach((piece) => {
      const row = rowOf(piece, runOf?.(piece) || null);
      if (kinds && !kinds.has(row.kind)) return;
      if (findings && row.status === "sound") return;
      if (owners && ![...piece.ownerIds].some((id) => owners.has(id))) return;
      const name = row.detail.toLowerCase();
      if (!words.every((word) => name.includes(word))) return;
      if (!groups.has(row.component)) groups.set(row.component, []);
      groups.get(row.component).push(row);
    });
    return [...groups]
      .sort(([a], [b]) => a.localeCompare(b))
      .map(([component, rows]) => ({ component, rows }));
  }

  function chainList(config, store) {
    let model = null;
    let runOf = null; // piece → its run in the mode's measurement
    let through = null; // { owners: Set, label } of the overview's selection
    const kinds = new Set(
      KINDS.filter(([, , listed]) => listed).map(([kind]) => kind),
    );
    let findingsOnly = false;

    const switches = element("div", "chain-switches");
    const kindButtons = KINDS.map(([kind, label]) => {
      const button = element("button", "chain-switch");
      button.type = "button";
      button.dataset.label = label;
      button.addEventListener("click", () => {
        if (kinds.has(kind)) kinds.delete(kind);
        else kinds.add(kind);
        render();
      });
      switches.appendChild(button);
      return [kind, button];
    });
    const findingsButton = element("button", "chain-switch", "findings");
    findingsButton.type = "button";
    findingsButton.title = "Lists only what its design leaves unsound";
    findingsButton.addEventListener("click", () => {
      findingsOnly = !findingsOnly;
      render();
    });
    switches.appendChild(findingsButton);

    const filter = element("input", "panel-input chain-filter");
    filter.type = "search";
    filter.placeholder = "Clock, node, namespace";
    filter.setAttribute("aria-label", "Filter the chains by name");
    filter.addEventListener("input", () => render());

    const narrowed = element("div", "chain-through");
    const narrowedText = element("span", "chain-through-text");
    const widen = element("button", "link-button", "all");
    widen.type = "button";
    widen.title = "Lists the chains of the whole system again";
    widen.addEventListener("click", () => {
      through = null;
      render();
    });
    narrowed.append(narrowedText, widen);

    const overview = element("button", "chain-row chain-overview");
    overview.type = "button";
    overview.append(
      element("span", "chain-dot chain-dot-overview"),
      element("span", "chain-name", "Overview"),
    );
    overview.title = "The trigger relations between the components";
    overview.addEventListener("click", () => store.navigate({ chain: "" }));

    const list = element("div", "chain-list");
    const body = element("div", "chain-body");
    body.append(overview, list);

    function rowButton(row) {
      const button = element("button", `chain-row chain-row-${row.status}`);
      button.type = "button";
      button.title = row.measured
        ? `${row.detail}\nmeasured ${row.measured}`
        : row.detail;
      button.dataset.key = row.key;
      const name = element("span", "chain-name", row.title);
      name.appendChild(element("small", "chain-summary", row.summary));
      button.append(
        element("span", `chain-dot chain-dot-${row.status}`),
        name,
        element("span", "chain-rate", row.rate || "—"),
      );
      button.addEventListener("click", () =>
        store.navigate({ chain: row.key }),
      );
      return button;
    }

    // Brings the row of the piece drawn into view, once the panes around
    // the list have taken their heights.
    function reveal() {
      setTimeout(
        () =>
          list
            .querySelector(".chain-row.active")
            ?.scrollIntoView({ block: "center" }),
        60,
      );
    }

    function mark() {
      const selected = store.get("chain");
      overview.classList.toggle("active", !selected);
      list.querySelectorAll(".chain-row").forEach((row) => {
        row.classList.toggle("active", row.dataset.key === selected);
      });
    }

    function render() {
      findingsButton.setAttribute("aria-pressed", String(findingsOnly));
      narrowed.hidden = !through;
      narrowedText.textContent = through ? `through ${through.label}` : "";
      list.replaceChildren();
      if (!model) {
        kindButtons.forEach(([, button]) => {
          button.textContent = button.dataset.label;
        });
        return;
      }
      const totals = model.summary();
      const count = {
        chain: totals.chains,
        trivial: totals.trivial,
        fragment: totals.fragments,
      };
      kindButtons.forEach(([kind, button]) => {
        button.textContent = `${button.dataset.label} ${count[kind]}`;
        button.setAttribute("aria-pressed", String(kinds.has(kind)));
      });
      const groups = groupsOf(model, {
        kinds,
        text: filter.value,
        findings: findingsOnly,
        owners: through?.owners || null,
        runOf,
      });
      if (!groups.length) {
        list.appendChild(
          element("p", "panel-empty", "No chain matches the filter."),
        );
      }
      groups.forEach(({ component, rows }) => {
        list.appendChild(element("div", "chain-component", component));
        rows.forEach((row) => list.appendChild(rowButton(row)));
      });
      mark();
    }

    store.onChange("chain", () => {
      mark();
      list
        .querySelector(".chain-row.active")
        ?.scrollIntoView({ block: "nearest" });
    });
    // The list is laid out once its pane shows.
    store.onChange("diagram", reveal);
    render();

    const pane = section("Chains", switches, filter, narrowed, body);
    pane.classList.add("chain-pane");
    return {
      pane,
      // The chains of the mode drawn, null while none is loaded, and what
      // the mode's measurement saw of each.
      setModel(next, nextRunOf = null) {
        // A new measurement of the chains listed keeps the list where it is.
        const same = next === model;
        model = next;
        runOf = nextRunOf;
        if (same) return render();
        through = null;
        render();
        reveal();
      },
      // Narrows the list to the pieces through `owners`, named `label`; null
      // lists the whole system.
      setThrough(next) {
        through = next;
        render();
      },
    };
  }

  Object.assign(chainList, { groupsOf, rowOf, rateSpan, kindOf, shortTitle });
  explore.chainList = chainList;
})();
