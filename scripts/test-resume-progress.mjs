import assert from "node:assert/strict";

export async function testResumeProgress({ page, dispatch, base, report }) {
  // The second work keeps its entry episode in a later playlist, as multi-list sources do.
  const code = `export const meta = {id:"fixture.resume",name:"续播测试源",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
    export default () => ({
      feed:{list:()=>({items:[
        {id:"single",title:"续播测试剧",type:"series",episodeCount:2,entryEpisodeId:"ep1"},
        {id:"lists",title:"多列表测试剧",type:"series",episodeCount:2,entryEpisodeId:"later"}
      ],next:null})},
      media:{
        getDetail({id}){if (id.startsWith("history-")) return {id,title:id,playlists:[
          {id:"main",next:id==="history-paged"?"more":null,episodes:[{id:"first",index:1,label:"首集"},{id:"shared",index:2,label:"首列表重复分集"}]},
          {id:"renamed",next:id==="history-renamed"?"more":null,episodes:[{id:"later",index:1,label:"迁移分集"},{id:"shared",index:2,label:"次列表重复分集"}]}
        ]};return id==="lists"
          ?{id,title:"多列表测试剧",playlists:[{id:"main",episodes:[{id:"first",index:1,label:"首列表分集"}]},{id:"other",episodes:[{id:"later",index:1,label:"次列表分集"}]}]}
          :{id,title:"续播测试剧",playlists:[{id:"main",episodes:[{id:"ep1",index:1,label:"第1集"},{id:"ep2",index:2,label:"第2集"}]}]};},
        listEpisodes:()=>({items:[{id:"later",index:3,label:"首列表分页分集"}],next:null}),
        resolvePlayback:()=>({streams:[{url:${JSON.stringify(base)}+"/clip.mp4",format:"progressive",label:"原画"}]})
      }
    });`;
  const imported = await dispatch({action:"import",params:{code}});
  assert(imported.ok, JSON.stringify(imported));
  await page.evaluate(() => localStorage.setItem("hpp.preferences", JSON.stringify({autoNext:false})));
  await page.reload();

  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  const rail = page.getByRole("navigation", {name:"主导航"});
  const details = page.getByRole("dialog", {name:"作品详情"});
  const watching = page.locator(".hg-watching video");
  const saved = () => page.waitForResponse(r => r.url().endsWith("/__hpp_test_ipc") && r.request().postDataJSON().action === "library.progress.set" && r.request().postDataJSON().params.positionSec >= 3);
  // The home queue is shuffled, so each work is continued whichever order it arrives in.
  const works = {"续播测试剧":"第1集 /", "多列表测试剧":"次列表分集 /"};
  for (let index = 0; index < 2; index++) {
    if (index) {
      await rail.getByRole("button", {name:"首页", exact:true}).click();
      await page.getByRole("button", {name:"下一个", exact:true}).click();
    }
    await page.waitForFunction(() => { const video = document.querySelector(".mode-preview video"); return video?.readyState >= 2 && video.currentTime > .1; });
    const title = await page.locator(".hg-preview-copy h1").innerText();
    assert(title in works, title);
    const stored = saved();
    await page.locator(".mode-preview video").evaluate(video => { video.currentTime = 3; video.dispatchEvent(new Event("timeupdate")); video.pause(); });
    await stored;

    await rail.getByRole("button", {name:"我的", exact:true}).click();
    await page.getByRole("navigation", {name:"片库分栏"}).getByRole("button", {name:/^历史/}).click();
    const card = page.locator(".hpp-local-entry").filter({hasText:title});
    assert.match(await card.innerText(), /看到 0:03/);
    await card.getByRole("button", {name:"继续观看", exact:true}).click();
    await details.getByRole("button", {name:"继续观看", exact:true}).click();
    await page.waitForFunction(() => { const video = document.querySelector(".hg-watching video"); return video?.readyState >= 2 && video.currentTime > .2; });
    const position = await watching.evaluate(video => video.currentTime);
    assert(position >= 3, `${title}: expected to resume at 3s, started at ${position}s`);
    const heading = await page.locator(".hg-watch-title").innerText();
    assert(heading.includes(works[title]), `${title}: expected ${works[title]}, got ${heading.replace(/\n/g, " | ")}`);
    await page.getByRole("button", {name:"返回", exact:true}).click();
  }
  report.passed.push("History continues an episode saved by the home feed: the recorded episode plays from its saved position, in single- and multi-list works");

  // All histories go through the host store. The last write is the record the user resumes.
  const cases = [
    {id:"history-renamed", records:[[undefined,"later",1],["old","later",3]], label:"迁移分集", seconds:3},
    {id:"history-newer-direct", records:[["old","later",3]], directUpdate:1, label:"迁移分集", seconds:1},
    {id:"history-exact-position", records:[["renamed","later",1],["old","later",3]], label:"迁移分集", seconds:1},
    {id:"history-known-list", records:[["renamed","shared",3]], label:"次列表重复分集", seconds:3},
    {id:"history-ambiguous", records:[["old","shared",3]], label:"首列表重复分集", seconds:0},
    {id:"history-paged", records:[["old","later",3]], label:"首列表分页分集", seconds:0},
    {id:"history-missing", records:[["old","gone",3]], label:"首集", seconds:0},
  ];
  for (const {id, records} of cases) {
    const params = {pluginId:"fixture.resume", mediaId:id};
    const put = await dispatch({action:"library.put", params:{pluginId:params.pluginId, item:{id,title:id,type:"series"}}});
    assert(put.ok, JSON.stringify(put));
    for (const [playlistId, episodeId, positionSec] of records) {
      const stored = await dispatch({action:"library.progress.set", params:{...params, playlistId, episodeId, positionSec}});
      assert(stored.ok, JSON.stringify(stored));
    }
  }
  await page.reload();
  await rail.getByRole("button", {name:"我的", exact:true}).click();
  await page.getByRole("navigation", {name:"片库分栏"}).getByRole("button", {name:/^历史/}).click();
  for (const {id, label, seconds, directUpdate} of cases) {
    await page.locator(".hpp-local-entry").filter({hasText:id}).getByRole("button", {name:"继续观看", exact:true}).click();
    const resume = details.getByRole("button", {name:"继续观看", exact:true});
    await resume.waitFor();
    if (directUpdate !== undefined) {
      const updated = await dispatch({action:"library.progress.set", params:{pluginId:"fixture.resume",mediaId:id,episodeId:"later",positionSec:directUpdate}});
      assert(updated.ok, JSON.stringify(updated));
    }
    await resume.click();
    const sampled = await page.waitForFunction(() => {
      const video = document.querySelector(".hg-watching video");
      if (video?.readyState >= 2 && video.currentTime > .2) { video.pause(); return video.currentTime; }
    });
    const time = await sampled.jsonValue();
    const heading = await page.locator(".hg-watch-title").innerText();
    assert(heading.includes(label), `${id}: expected ${label}, got ${heading.replace(/\n/g, " | ")}`);
    assert(time >= seconds && time < seconds + 1, `${id}: expected resume at ${seconds}s, got ${time}s`);
    await page.getByRole("button", {name:"返回", exact:true}).click();
  }
  assert.deepEqual(errors, []);
  report.passed.push("History resumes across a playlist rename only when the recorded episode has a unique destination; exact progress and existing fallbacks keep their priority");
}
