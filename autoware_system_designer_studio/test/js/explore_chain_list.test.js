// Unit tests for the Explore chain list: the row of a piece and the rows a
// choice of kinds, words, findings and nodes leaves, on a stub window.

const test = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");

const JS_DIR = path.join(
  __dirname,
  "..",
  "..",
  "autoware_system_designer_studio",
  "web",
  "js",
);

global.window = {
  SD: {
    activities: {},
    widgets: {
      element: () => ({}),
      section: () => ({}),
    },
  },
};
require(path.join(JS_DIR, "activities", "explore", "chain_list.js"));
const { groupsOf, rowOf, rateSpan, shortTitle } =
  window.SD.activities.explore.chainList;
const { ChainModel } = require(path.join(JS_DIR, "diagrams", "chain_model.js"));
const { build } = require("./support/event_graph_builder.js");

// A lidar drives a filter; an imu publishes to nobody; nothing triggers the
// loader the filter reads its map from.
const model = () =>
  new ChainModel(
    build({
      nodes: [
        {
          name: "lidar",
          outputs: ["points"],
          processes: [
            { name: "scan", type: "periodic", frequency: 10, to: ["points"] },
          ],
        },
        {
          name: "imu",
          outputs: [{ name: "imu", type: "imu" }],
          processes: [
            { name: "tick", type: "periodic", frequency: 100, to: ["imu"] },
          ],
        },
        {
          name: "loader",
          outputs: [{ name: "map", type: "map" }],
          processes: [{ name: "load", to: ["map"] }],
        },
        {
          name: "filter",
          inputs: ["points", { name: "map", type: "map" }],
          processes: [{ name: "run", type: "and", on: ["points", "map"] }],
        },
      ],
      links: [
        ["lidar", "points", "filter", "points"],
        ["loader", "map", "filter", "map"],
      ],
    }),
  );

const keys = (groups) =>
  groups.map(({ component, rows }) => [component, rows.map((row) => row.key)]);

test("a row names its piece, its rate and what its design leaves unsound", () => {
  const m = model();
  assert.deepEqual(rowOf(m.get("/comp/lidar:scan")), {
    key: "/comp/lidar:scan",
    kind: "chain",
    component: "lidar",
    title: "comp/lidar:scan",
    detail: "/comp/lidar:scan",
    rate: "10Hz",
    nodes: 2,
    events: 4,
    findings: 1,
    measured: "",
    status: "finding",
    summary: "2 nodes · 1 finding",
  });
  // A clock that left its declared rate outranks the findings of the design.
  const strayed = rowOf(m.get("/comp/lidar:scan"), {
    rates: [7.5],
    state: "off",
  });
  assert.deepEqual(
    [strayed.status, strayed.measured, strayed.summary],
    ["strayed", "7.5Hz", "2 nodes · 1 finding · ran at 7.5Hz"],
  );
  const kept = rowOf(m.get("/comp/imu:tick"), { rates: [99], state: "kept" });
  assert.deepEqual([kept.status, kept.measured], ["sound", "99Hz"]);
  const trivial = rowOf(m.get("/comp/imu:tick"));
  assert.deepEqual(
    [trivial.kind, trivial.status, trivial.summary],
    ["trivial", "sound", "1 node"],
  );
  // That a fragment is unclocked is its kind, not one of its findings.
  const fragment = rowOf(m.fragments[0]);
  assert.deepEqual(
    [fragment.kind, fragment.status, fragment.rate, fragment.summary],
    ["fragment", "unclocked", "", "3 events · no clock reaches it · 1 finding"],
  );
});

test("the rows are grouped by component and kept by kind, word, finding and node", () => {
  const m = model();
  // A fragment is keyed and filed by the first of its events.
  const fragment = ["filter", ["~/comp/filter:input_map"]];
  assert.deepEqual(keys(groupsOf(m)), [
    fragment,
    ["imu", ["/comp/imu:tick"]],
    ["lidar", ["/comp/lidar:scan"]],
  ]);
  assert.deepEqual(
    keys(groupsOf(m, { kinds: new Set(["chain", "fragment"]) })),
    [fragment, ["lidar", ["/comp/lidar:scan"]]],
  );
  assert.deepEqual(keys(groupsOf(m, { text: "LIDAR sc" })), [
    ["lidar", ["/comp/lidar:scan"]],
  ]);
  assert.deepEqual(keys(groupsOf(m, { findings: true })), [
    fragment,
    ["lidar", ["/comp/lidar:scan"]],
  ]);
  assert.deepEqual(keys(groupsOf(m, { owners: new Set(["n.filter"]) })), [
    fragment,
    ["lidar", ["/comp/lidar:scan"]],
  ]);
  assert.deepEqual(groupsOf(m, { text: "nothing" }), []);
  // A chain whose clock strayed in the measurement is a finding too.
  const runOf = (piece) =>
    piece.key === "/comp/imu:tick" ? { rates: [0], state: "silent" } : null;
  assert.deepEqual(
    keys(groupsOf(m, { findings: true, runOf })).map(([name]) => name),
    ["filter", "imu", "lidar"],
  );
});

test("rates read as one span and a title drops its namespace", () => {
  assert.equal(rateSpan([]), "");
  assert.equal(rateSpan([0]), "once");
  assert.equal(rateSpan([33.3333]), "33.333Hz");
  assert.equal(rateSpan([1, 10, 100]), "1Hz–100Hz");
  assert.equal(shortTitle("/a/b/c/node:event"), "c/node:event");
  assert.equal(
    shortTitle("/a/{left,right}/lidar:scan"),
    "{left,right}/lidar:scan",
  );
  assert.equal(shortTitle("/a/b/node +2"), "b/node +2");
  // Many peers are counted behind the first, and so are their events.
  assert.equal(
    shortTitle("{/s/cam/c0,/s/cam/c1,/s/lidar/top/driver,/v2i/wrapper}:a|b|c"),
    "{cam/c0 +3}:a +2",
  );
  assert.equal(
    shortTitle("/s/{a,b,c,d}/lidar:decoder_0"),
    "{a +3}/lidar:decoder_0",
  );
});
