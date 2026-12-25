// Event graphs built by hand for the unit tests of the modules that read
// them.

const path = require("node:path");

const { EventGraph } = require(
  path.join(
    __dirname,
    "..",
    "..",
    "..",
    "autoware_system_designer_studio",
    "web",
    "js",
    "diagrams",
    "event_graph.js",
  ),
);

// ── Graph builder ───────────────────────────────────────────────────────────

// nodes: [{ name, inputs: [name | { name, type }], outputs: [name | { name,
// type }], processes: [{ name, type, frequency, latency, condition, on:
// [input names], latch: [input names], to: [output names], after: [process
// names], fills: [queue names], reads: [queue names] }] }]; links: [[nodeA,
// output, nodeB, input]]. A port's type is its message type, "cloud" by
// default. `latency` is the process's expected run in ms; `condition`
// marks a nested trigger condition, a gate that runs nothing. A queue named
// by `fills` or `reads` is a queue event of the node.
function build({ nodes, links = [] }) {
  const events = new Map();
  const event = (id, name, type) => {
    if (!events.has(id)) {
      events.set(id, {
        unique_id: id,
        name,
        type,
        trigger_ids: [],
        latch_ids: [],
        action_ids: [],
        read_ids: [],
        reader_ids: [],
      });
    }
    return events.get(id);
  };
  const trigger = (from, to) => {
    if (!to.trigger_ids.includes(from.unique_id)) {
      to.trigger_ids.push(from.unique_id);
    }
    if (!from.action_ids.includes(to.unique_id)) {
      from.action_ids.push(to.unique_id);
    }
  };

  const port = (spec) =>
    typeof spec === "string" ? { name: spec, type: "cloud" } : spec;
  const children = nodes.map((node) => {
    const inPorts = (node.inputs || []).map(port).map(({ name, type }) => ({
      unique_id: `${node.name}.port.in.${name}`,
      name,
      message_type: type,
      topic: `/${node.name}_${name}`,
      event: event(`${node.name}.in.${name}`, `input_${name}`, "on_input"),
    }));
    const outPorts = (node.outputs || []).map(port).map(({ name, type }) => ({
      unique_id: `${node.name}.port.out.${name}`,
      name,
      message_type: type,
      topic: `/${node.name}_${name}`,
      event: event(`${node.name}.out.${name}`, `output_${name}`, "to_output"),
    }));
    const processes = (node.processes || []).map((p) => {
      const e = event(`${node.name}.${p.name}`, p.name, p.type ?? null);
      if (p.frequency !== undefined) e.frequency_hz = p.frequency;
      if (p.latency !== undefined) e.expected_latency_ms = p.latency;
      if (p.condition) e.process_event = false;
      return e;
    });
    const queues = [];
    const queue = (name) => {
      const id = `${node.name}.q.${name}`;
      if (!events.has(id)) queues.push(event(id, name, "queue"));
      return events.get(id);
    };
    (node.processes || []).forEach((p, i) => {
      (p.on || []).forEach((input) =>
        trigger(events.get(`${node.name}.in.${input}`), processes[i]),
      );
      (p.latch || []).forEach((input) => {
        const from = events.get(`${node.name}.in.${input}`);
        trigger(from, processes[i]);
        processes[i].latch_ids.push(from.unique_id);
      });
      (p.after || []).forEach((name) =>
        trigger(events.get(`${node.name}.${name}`), processes[i]),
      );
      (p.to || []).forEach((output) =>
        trigger(processes[i], events.get(`${node.name}.out.${output}`)),
      );
      (p.fills || []).forEach((name) => trigger(processes[i], queue(name)));
      (p.reads || []).forEach((name) => {
        const q = queue(name);
        processes[i].read_ids.push(q.unique_id);
        q.reader_ids.push(processes[i].unique_id);
      });
    });
    return {
      unique_id: `n.${node.name}`,
      name: node.name,
      path: `/${node.component || "comp"}/${node.name}`,
      entity_type: "node",
      in_ports: inPorts,
      out_ports: outPorts,
      events: [...processes, ...queues],
      children: [],
    };
  });

  links.forEach(([a, output, b, input]) =>
    trigger(events.get(`${a}.out.${output}`), events.get(`${b}.in.${input}`)),
  );

  return new EventGraph().build({
    unique_id: "root",
    name: "root",
    path: "/",
    entity_type: "system",
    children,
  });
}

module.exports = { build };
