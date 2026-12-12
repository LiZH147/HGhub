import assert from "node:assert/strict";
import { buildCatalogue, episodeIdentity, progressByEpisode, workStatus, observedPlaybackStatus } from "../src/plugins/watchStatus.ts";
import type { Playlist } from "../src/plugins/protocol";

const lists: Playlist[] = [
  { id: "a", episodes: [{id: "a1", index: 1, episodeNumber: 1}, {id: "a2", index: 2, episodeNumber: 2}] },
  { id: "b", episodes: [{id: "b1", index: 1, episodeNumber: 1}, {id: "b2", index: 2, episodeNumber: 2}] },
  { id: "extras", kind: "extra", episodes: [{id: "preview", index: 1, episodeNumber: 1}] },
];
const catalogue = buildCatalogue(lists);
const watched = [{playlistId: "a", episodeId: "a1", completed: true}, {playlistId: "b", episodeId: "b2", completed: true}];
assert.equal(observedPlaybackStatus(90, 100, false), "completed");
assert.equal(observedPlaybackStatus(89, 100, false), "watched");
assert.equal(observedPlaybackStatus(90, undefined, false), "watched");
assert.equal(observedPlaybackStatus(0, undefined, true), "completed");
assert.equal(observedPlaybackStatus(0, 100, false), undefined);
assert.equal(workStatus(catalogue, watched, 2), "completed");
assert.equal(workStatus(catalogue, watched, 3), "watched");
assert.equal(workStatus(buildCatalogue([{...lists[0], next: "next"}]), watched, 2), "watched");
assert.equal(progressByEpisode(catalogue, watched).get(episodeIdentity(catalogue, "a", "a2")), "completed");
assert.equal(progressByEpisode(catalogue, watched).get(episodeIdentity(catalogue, "extras", "preview")), undefined);
assert.equal(workStatus(catalogue, [{playlistId: "a", episodeId: "a1"}]), "watched");

const splitRoutes = buildCatalogue([
  lists[0],
  {id: "second", episodes: [{id: "third", index: 1, episodeNumber: 3}]},
]);
assert.equal(workStatus(splitRoutes, [...watched, {playlistId: "a", episodeId: "a2", completed: true}]), "watched");
assert.equal(workStatus(splitRoutes, [
  ...watched, {playlistId: "a", episodeId: "a2", completed: true}, {playlistId: "second", episodeId: "third", completed: true},
]), "completed");
