// Chain Model Module
// The event graph of a system cut into the pieces a reader asks about one at
// a time. A chain is what one set of peer clock roots paces: the events a
// clock of the set reaches. A fragment is a connected group of linked events
// no clock reaches. Every linked event is in at least one chain or in exactly
// one fragment. Each piece carries its findings, what its design leaves
// unsound, and its context: the events next to it that belong to another
// piece, which a drawing of the piece shows as its surroundings. A measurement
// of the system adds the run of a chain: the rate its clocks ran at against
// the rate they declare.
// Free of the DOM, so the same module runs under node for the unit tests.

(function () {
  // What a finding says, by kind.
  const FINDINGS = {
    unclocked: "no clock reaches these events",
    mismatch: "an and gate whose triggers run at different rates",
    unpaced: "an and gate that waits for a trigger no clock reaches",
    untyped: "a process whose trigger type is not declared",
  };

  // Share of its declared rate a clock may run off by before its chain is
  // reported off, as the sequence diagram warns of a rate.
  const RATE_TOLERANCE = 0.2;

  // The longest namespace every path lies in, "/" when they share none.
  function commonPath(paths) {
    const split = paths.map((path) => path.split("/").filter(Boolean));
    const first = split[0] || [];
    let depth = 0;
    while (
      depth < first.length &&
      split.every((segments) => segments[depth] === first[depth])
    ) {
      depth += 1;
    }
    return `/${first.slice(0, depth).join("/")}`;
  }

  // The event graph class, beside this file under node and on the page.
  const graphClass = () =>
    typeof module !== "undefined" && module.exports
      ? require("./event_graph.js").EventGraph
      : window.EventGraph;

  // Structure root → its model, cut once.
  const cutOf = new WeakMap();

  class ChainModel {
    static FINDINGS = FINDINGS;

    // The chains of the structure under `root`, cut once per structure and
    // shared by the views that read them.
    static of(root) {
      if (!cutOf.has(root)) {
        const graph = new (graphClass())();
        graph.build(root);
        cutOf.set(root, new ChainModel(graph));
      }
      return cutOf.get(root);
    }

    // The title of the chain of `sourceIds`: its source's path and event, or
    // for peer sources the paths folded into one, the segments they differ in
    // braced: `/sensing/lidar/{left,right,top}/lidar:decoder_0`.
    static title(graph, sourceIds) {
      const sources = sourceIds.map((id) => ({
        path: graph.ownerOf(id)?.path || "",
        name: graph.events.get(id)?.name || "",
      }));
      if (sources.length === 1) {
        return `${sources[0].path}:${sources[0].name}`;
      }
      const names = [...new Set(sources.map((s) => s.name))];
      const split = sources.map((s) => s.path.split("/"));
      const depth = Math.max(...split.map((s) => s.length));
      const same = (index) =>
        split.every(
          (s) => s.length === split[0].length && s[index] === split[0][index],
        );
      let head = 0;
      while (head < depth && same(head)) head += 1;
      let tail = 0;
      while (
        tail < depth - head &&
        same(split[0].length - 1 - tail) &&
        split.every((s) => s.length === split[0].length)
      ) {
        tail += 1;
      }
      const middle = [
        ...new Set(
          split.map((s) => s.slice(head, s.length - tail).join("/") || "·"),
        ),
      ].sort();
      const path = [
        ...split[0].slice(0, head),
        `{${middle.join(",")}}`,
        ...split[0].slice(split[0].length - tail),
      ].join("/");
      return `${path}:${names.join("|")}`;
    }

    constructor(graph) {
      this.graph = graph;
      this.chains = []; // clock-rooted chains, by component then title
      this.fragments = []; // unclocked fragments, the largest first
      this.byKey = new Map();
      this.keysOfEvent = new Map(); // eventId → [key] of the pieces holding it
      this.build();
    }

    // ── Construction ────────────────────────────────────────────────────────────

    build() {
      const { graph } = this;
      this.chains = [];
      this.fragments = [];
      this.byKey.clear();
      this.keysOfEvent.clear();

      const chainOfRoot = new Map();
      graph.peerRoots().forEach((sourceIds) => {
        const chain = this._piece("chain", this._eventKey(sourceIds[0]));
        chain.sourceIds = [...sourceIds];
        chain.title = ChainModel.title(graph, sourceIds);
        chain.rates = [
          ...new Set(
            sourceIds
              .map((id) => graph.events.get(id)?.frequency)
              .filter((rate) => rate !== null && rate !== undefined),
          ),
        ].sort((a, b) => a - b);
        sourceIds.forEach((id) => chainOfRoot.set(id, chain));
        this.chains.push(chain);
      });
      graph.clocksOf.forEach((roots, eventId) => {
        roots.forEach((rootId) =>
          chainOfRoot.get(rootId)?.eventIds.add(eventId),
        );
      });

      this._fragments().forEach((eventIds) => {
        const ordered = this._ordered(eventIds);
        const fragment = this._piece(
          "fragment",
          `~${this._eventKey(ordered[0])}`,
        );
        fragment.eventIds = eventIds;
        fragment.sourceIds = [];
        fragment.rates = [];
        this.fragments.push(fragment);
      });

      [...this.chains, ...this.fragments].forEach((piece) =>
        this._describe(piece),
      );
      this.chains.sort(
        (a, b) =>
          a.component.localeCompare(b.component) ||
          a.title.localeCompare(b.title),
      );
      this.fragments.sort(
        (a, b) =>
          b.eventIds.size - a.eventIds.size || a.title.localeCompare(b.title),
      );
      [...this.chains, ...this.fragments].forEach((piece) => {
        this.byKey.set(piece.key, piece);
        piece.eventIds.forEach((id) => {
          if (!this.keysOfEvent.has(id)) this.keysOfEvent.set(id, []);
          this.keysOfEvent.get(id).push(piece.key);
        });
      });
      return this;
    }

    _piece(kind, key) {
      return {
        kind,
        key,
        title: "",
        eventIds: new Set(),
        contextIds: new Set(),
        ownerIds: new Set(),
        components: [],
        component: "/",
        endIds: [],
        findings: [],
        trivial: false,
      };
    }

    // What names an event across builds: ids are name hashes that change with
    // the design, the path of the owner and the name of the event stay.
    _eventKey(eventId) {
      const event = this.graph.events.get(eventId);
      return `${this.graph.ownerOf(eventId)?.path || ""}:${event?.name || eventId}`;
    }

    _ordered(eventIds) {
      return [...eventIds].sort((a, b) =>
        this._eventKey(a).localeCompare(this._eventKey(b)),
      );
    }

    // The linked events no clock reaches, as the sets the relations between
    // them join: triggers either way and queue reads.
    _fragments() {
      const { graph } = this;
      const loose = new Set(
        [...graph.activeIds].filter((id) => !graph.clocksOf.has(id)),
      );
      const seen = new Set();
      const sets = [];
      loose.forEach((startId) => {
        if (seen.has(startId)) return;
        const set = new Set([startId]);
        const stack = [startId];
        seen.add(startId);
        while (stack.length) {
          this._neighbours(stack.pop()).forEach((nextId) => {
            if (!loose.has(nextId) || seen.has(nextId)) return;
            seen.add(nextId);
            set.add(nextId);
            stack.push(nextId);
          });
        }
        sets.push(set);
      });
      return sets;
    }

    // The events one relation away from an event, in either direction.
    _neighbours(eventId) {
      const { graph } = this;
      return [
        ...(graph.pred.get(eventId) || []),
        ...(graph.succ.get(eventId) || []),
        ...graph.queuesReadBy(eventId),
        ...graph.readersOfQueue(eventId),
      ];
    }

    // Everything of a piece that follows from the events it holds.
    _describe(piece) {
      const { graph } = this;
      const paths = new Set();
      piece.eventIds.forEach((id) => {
        const event = graph.events.get(id);
        piece.ownerIds.add(event.ownerId);
        paths.add(graph.ownerOf(id)?.path || "");
        this._neighbours(id).forEach((nextId) => {
          if (!piece.eventIds.has(nextId)) piece.contextIds.add(nextId);
        });
      });
      piece.components = [
        ...new Set([...piece.ownerIds].map((id) => this._componentOf(id))),
      ].sort();
      piece.endIds = [...piece.eventIds].filter((id) =>
        graph.chainEndIds.has(id),
      );

      if (piece.kind === "chain") {
        const home = new Set(
          piece.sourceIds.map((id) => graph.events.get(id).ownerId),
        );
        piece.trivial = [...piece.ownerIds].every((id) => home.has(id));
        piece.component = this._componentOf(
          graph.events.get(piece.sourceIds[0]).ownerId,
        );
      } else {
        // Named by what its events share: the event itself, their node,
        // their namespace, or the first of the nodes when they share none.
        const ordered = this._ordered(piece.eventIds);
        const owners = [...paths].sort();
        const within = commonPath(owners);
        if (ordered.length === 1) piece.title = this._eventKey(ordered[0]);
        else if (owners.length === 1 || within !== "/") piece.title = within;
        else piece.title = `${owners[0]} +${owners.length - 1}`;
        piece.component = this._componentOf(
          graph.events.get(ordered[0]).ownerId,
        );
        piece.findings.push({ kind: "unclocked", eventId: ordered[0] });
      }

      this._ordered(piece.eventIds).forEach((id) => {
        const event = graph.events.get(id);
        if (graph.rateMismatch(event)) {
          piece.findings.push({ kind: "mismatch", eventId: id });
        }
        if (piece.kind === "chain" && this._unpaced(event)) {
          piece.findings.push({ kind: "unpaced", eventId: id });
        }
        if (event.kind === "process" && !event.type) {
          piece.findings.push({ kind: "untyped", eventId: id });
        }
      });
    }

    // The name of the component a node lies in, its own where it lies in
    // none: components are told apart by name, several may share a namespace.
    _componentOf(ownerId) {
      const { graph } = this;
      return (
        graph.componentOf(ownerId)?.name ||
        graph.instances.get(ownerId)?.data.name ||
        ""
      );
    }

    // An and gate fires once every trigger has arrived, so one no clock
    // reaches holds it for good. A latch gates the event once and is left out.
    _unpaced(event) {
      if (event.type !== "and") return false;
      const latches = new Set(event.latches || []);
      return (this.graph.pred.get(event.id) || []).some(
        (id) => !latches.has(id) && !this.graph.clocksOf.has(id),
      );
    }

    // ── Queries ─────────────────────────────────────────────────────────────────

    get(key) {
      return this.byKey.get(key) || null;
    }

    // The pieces holding an event: the chains of every clock reaching it, or
    // the fragment it lies in.
    of(eventId) {
      return (this.keysOfEvent.get(String(eventId)) || []).map((key) =>
        this.byKey.get(key),
      );
    }

    // The pieces with an event of one of `ownerIds`.
    through(ownerIds) {
      const owners = ownerIds instanceof Set ? ownerIds : new Set(ownerIds);
      return [...this.chains, ...this.fragments].filter((piece) =>
        [...piece.ownerIds].some((id) => owners.has(id)),
      );
    }

    // What a drawing of the structure keeps of a piece: the ids of the
    // entities its events lie in and of the ports its port events stand for.
    lens(piece) {
      const ports = new Set();
      piece.eventIds.forEach((id) => {
        const port = this.graph.events.get(id)?.port;
        if (port?.unique_id) ports.add(String(port.unique_id));
      });
      return { boxes: new Set(piece.ownerIds), ports };
    }

    // The topics a piece runs over, those of its port events, sorted.
    topicsOf(piece) {
      const topics = new Set();
      piece.eventIds.forEach((id) => {
        const topic = this.graph.events.get(id)?.port?.topic;
        if (topic) topics.add(topic);
      });
      return [...topics].sort();
    }

    // The pieces through the entity `id`: those with an event of it or, for
    // one that holds others, of an entity inside it.
    throughEntity(id) {
      const owners = new Set();
      const visit = (instance) => {
        if (!instance?.unique_id) return;
        owners.add(String(instance.unique_id));
        (instance.children || []).forEach(visit);
      };
      visit(this.graph.instances.get(String(id))?.data);
      return this.through(owners);
    }

    // The piece a stored key names. A key written before the design changed
    // may name a clock that has since joined other peers: the chain holding
    // that clock answers to it.
    resolve(key) {
      if (!key) return null;
      const exact = this.byKey.get(key);
      if (exact) return exact;
      return (
        this.chains.find((chain) =>
          chain.sourceIds.some((id) => this._eventKey(id) === key),
        ) || null
      );
    }

    // What `measured` saw of a chain's clocks: the rates they ran at, lowest
    // first, and whether they kept the rates they declare: "silent" once a
    // clock did not run, "off" once one ran more than a fifth away from its
    // rate, else "kept". Null for a fragment and where the measurement holds
    // none of the clocks.
    run(piece, measured) {
      if (!measured?.rateOf || piece.kind !== "chain") return null;
      const rates = [];
      const states = new Set();
      piece.sourceIds.forEach((id) => {
        const event = this.graph.events.get(id);
        const hit = measured.rateOf(this.graph, event);
        if (!hit) return;
        rates.push(hit.rate_hz);
        const declared = event.frequency;
        if (!(declared > 0)) return;
        if (hit.rate_hz === 0) states.add("silent");
        else if (Math.abs(hit.rate_hz - declared) > declared * RATE_TOLERANCE)
          states.add("off");
      });
      if (!rates.length) return null;
      return {
        rates: rates.sort((a, b) => a - b),
        state: ["silent", "off"].find((state) => states.has(state)) || "kept",
      };
    }

    summary() {
      const trivial = this.chains.filter((chain) => chain.trivial).length;
      return {
        chains: this.chains.length - trivial,
        trivial,
        fragments: this.fragments.length,
        events: this.graph.activeIds.size,
      };
    }
  }

  if (typeof module !== "undefined" && module.exports) {
    module.exports = { ChainModel };
  } else {
    window.ChainModel = ChainModel;
  }
})();
