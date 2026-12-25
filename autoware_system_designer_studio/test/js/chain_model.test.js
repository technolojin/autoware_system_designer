// Unit tests for the chain model, on hand-built event graphs.
// Run with: node --test test/js/*.test.js

const test = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");

const { ChainModel } = require(
  path.join(
    __dirname,
    "..",
    "..",
    "autoware_system_designer_studio",
    "web",
    "js",
    "diagrams",
    "chain_model.js",
  ),
);
const { build } = require("./support/event_graph_builder.js");

// A lidar at 10 Hz drives a filter, a planner and a fusion; a gnss at 1 Hz
// joins the fusion on another message type; an imu at 100 Hz publishes to
// nobody; the planner also waits for a map whose loader nothing triggers.
// The export carries the rate of every paced event; the fusion's inputs get
// theirs here.
const system = () => {
  const graph = design();
  graph.events.get("fusion.in.points").frequency = 10;
  graph.events.get("fusion.in.fix").frequency = 1;
  return graph;
};

const design = () =>
  build({
    nodes: [
      {
        name: "lidar",
        component: "sense",
        outputs: ["points"],
        processes: [
          { name: "scan", type: "periodic", frequency: 10, to: ["points"] },
        ],
      },
      {
        name: "imu",
        component: "sense",
        outputs: [{ name: "imu", type: "imu" }],
        processes: [
          { name: "tick", type: "periodic", frequency: 100, to: ["imu"] },
        ],
      },
      {
        name: "gnss",
        component: "sense",
        outputs: [{ name: "fix", type: "fix" }],
        processes: [
          { name: "tick", type: "periodic", frequency: 1, to: ["fix"] },
        ],
      },
      {
        name: "filter",
        component: "perc",
        inputs: ["points"],
        outputs: [{ name: "objects", type: "objects" }],
        processes: [
          { name: "run", type: "on_input", on: ["points"], to: ["objects"] },
        ],
      },
      {
        name: "fusion",
        component: "loc",
        inputs: ["points", { name: "fix", type: "fix" }],
        outputs: [{ name: "pose", type: "pose" }],
        processes: [
          { name: "fuse", type: "and", on: ["points", "fix"], to: ["pose"] },
        ],
      },
      {
        name: "loader",
        component: "map",
        outputs: [{ name: "map", type: "map" }],
        processes: [{ name: "load", to: ["map"] }],
      },
      {
        name: "planner",
        component: "plan",
        inputs: [
          { name: "objects", type: "objects" },
          { name: "map", type: "map" },
        ],
        outputs: [{ name: "path", type: "path" }],
        processes: [
          { name: "plan", type: "and", on: ["objects", "map"], to: ["path"] },
        ],
      },
    ],
    links: [
      ["lidar", "points", "filter", "points"],
      ["lidar", "points", "fusion", "points"],
      ["gnss", "fix", "fusion", "fix"],
      ["filter", "objects", "planner", "objects"],
      ["loader", "map", "planner", "map"],
    ],
  });

const kinds = (piece) => piece.findings.map((f) => `${f.kind}@${f.eventId}`);

test("every clock set is a chain and the unclocked rest is fragments", () => {
  const model = new ChainModel(system());
  assert.deepEqual(model.summary(), {
    chains: 2,
    trivial: 1,
    fragments: 1,
    events: model.graph.activeIds.size,
  });
  assert.deepEqual(
    model.chains.map((chain) => [chain.key, chain.trivial, chain.rates]),
    [
      ["/sense/gnss:tick", false, [1]],
      ["/sense/imu:tick", true, [100]],
      ["/sense/lidar:scan", false, [10]],
    ],
  );
  const linked = new Set(
    [...model.chains, ...model.fragments].flatMap((piece) => [
      ...piece.eventIds,
    ]),
  );
  assert.deepEqual(linked, new Set(model.graph.activeIds));
});

test("a chain holds what its clocks reach and its context what lies beside", () => {
  const model = new ChainModel(system());
  const lidar = model.get("/sense/lidar:scan");
  assert.ok(
    ["lidar.scan", "filter.run", "fusion.fuse", "planner.plan"].every((id) =>
      lidar.eventIds.has(id),
    ),
  );
  assert.ok(!lidar.eventIds.has("loader.load"));
  assert.deepEqual([...lidar.contextIds].sort(), [
    "fusion.in.fix",
    "planner.in.map",
  ]);
  // The fixture's nodes sit right under the root, each its own component.
  assert.deepEqual(lidar.components, ["filter", "fusion", "lidar", "planner"]);
  assert.equal(lidar.component, "lidar");
  assert.deepEqual(lidar.endIds.sort(), [
    "fusion.out.pose",
    "planner.out.path",
  ]);
});

test("findings name what the design of a piece leaves unsound", () => {
  const model = new ChainModel(system());
  assert.deepEqual(kinds(model.get("/sense/lidar:scan")), [
    "mismatch@fusion.fuse",
    "unpaced@planner.plan",
  ]);
  assert.deepEqual(kinds(model.get("/sense/gnss:tick")), [
    "mismatch@fusion.fuse",
  ]);
  assert.deepEqual(kinds(model.get("/sense/imu:tick")), []);
  const [fragment] = model.fragments;
  assert.equal(fragment.key, "~/map/loader:load");
  assert.equal(fragment.title, "/map/loader +1");
  assert.deepEqual([...fragment.eventIds].sort(), [
    "loader.load",
    "loader.out.map",
    "planner.in.map",
  ]);
  assert.deepEqual(kinds(fragment), [
    "unclocked@loader.load",
    "untyped@loader.load",
  ]);
  assert.deepEqual([...fragment.contextIds], ["planner.plan"]);
});

test("an event answers with every piece holding it", () => {
  const model = new ChainModel(system());
  assert.deepEqual(
    model.of("fusion.fuse").map((piece) => piece.key),
    ["/sense/gnss:tick", "/sense/lidar:scan"],
  );
  assert.deepEqual(
    model.of("loader.load").map((piece) => piece.key),
    ["~/map/loader:load"],
  );
  assert.deepEqual(model.of("nothing"), []);
  assert.deepEqual(
    model.through(["n.planner"]).map((piece) => piece.key),
    ["/sense/lidar:scan", "~/map/loader:load"],
  );
});

test("peer clocks share one chain, which answers to the key of each", () => {
  const lidar = (name) => ({
    name,
    component: "sense",
    outputs: ["points"],
    processes: [
      { name: "scan", type: "periodic", frequency: 10, to: ["points"] },
    ],
  });
  const model = new ChainModel(
    build({
      nodes: [
        lidar("left"),
        lidar("right"),
        {
          name: "concat",
          component: "sense",
          inputs: ["a", "b"],
          outputs: ["points"],
          processes: [
            { name: "merge", type: "and", on: ["a", "b"], to: ["points"] },
          ],
        },
      ],
      links: [
        ["left", "points", "concat", "a"],
        ["right", "points", "concat", "b"],
      ],
    }),
  );
  assert.equal(model.chains.length, 1);
  const [chain] = model.chains;
  assert.equal(chain.title, "/sense/{left,right}:scan");
  assert.equal(chain.key, "/sense/left:scan");
  assert.equal(model.resolve("/sense/left:scan"), chain);
  assert.equal(model.resolve("/sense/right:scan"), chain);
  assert.equal(model.resolve("/sense/gone:scan"), null);
  assert.equal(model.resolve(""), null);
  assert.deepEqual(chain.findings, []);
});

test("a measurement tells whether the clocks of a chain kept their rates", () => {
  const model = new ChainModel(system());
  // What the run saw of each clock, by event id; a clock left out was not seen.
  const measured = (rates) => ({
    rateOf: (graph, event) =>
      event.id in rates ? { rate_hz: rates[event.id], via: "timer" } : null,
  });
  const run = (key, rates) => model.run(model.get(key), measured(rates));

  assert.deepEqual(run("/sense/lidar:scan", { "lidar.scan": 9.5 }), {
    rates: [9.5],
    state: "kept",
  });
  assert.deepEqual(run("/sense/lidar:scan", { "lidar.scan": 7.9 }), {
    rates: [7.9],
    state: "off",
  });
  assert.deepEqual(run("/sense/lidar:scan", { "lidar.scan": 0 }), {
    rates: [0],
    state: "silent",
  });
  assert.equal(run("/sense/lidar:scan", {}), null);
  assert.equal(model.run(model.get("/sense/lidar:scan"), null), null);
  assert.equal(
    model.run(model.fragments[0], measured({ "loader.load": 1 })),
    null,
  );
});

test("a piece is told as a lens on the structure and found through an entity", () => {
  const graph = system();
  const model = new ChainModel(graph);
  const lidar = model.get("/sense/lidar:scan");
  const lens = model.lens(lidar);
  assert.deepEqual(lens.boxes, lidar.ownerIds);
  // The ports of the chain's port events, not its process events.
  const ports = [...lidar.eventIds]
    .map((id) => graph.events.get(id).port?.unique_id)
    .filter(Boolean)
    .map(String);
  assert.ok(ports.length > 0);
  assert.deepEqual([...lens.ports].sort(), ports.sort());

  const keys = (pieces) => pieces.map((piece) => piece.key).sort();
  const owner = [...lidar.ownerIds][0];
  assert.ok(keys(model.throughEntity(owner)).includes("/sense/lidar:scan"));
  // The root holds every entity, so every piece runs through it.
  const root = [...graph.instances].find(([, entry]) => entry.depth === 0)[0];
  assert.deepEqual(
    keys(model.throughEntity(root)),
    keys([...model.chains, ...model.fragments]),
  );
  assert.deepEqual(model.throughEntity("none"), []);
});
