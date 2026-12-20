import assert from "node:assert/strict";

export async function testWatchStatus({ page, dispatch, base, report }) {
  const code = `export const meta = {id:"fixture.watch-status",name:"观看状态测试",version:"1.0.0",protocol:1,allowInsecureHttp:true,defaultHeaders:{"X-Fixture-Token":"local-fixture"}};
    export default () => {
      let count = 1;
      const item = () => ({id:"show",title:"测试剧集",type:"series",episodeCount:count,entryEpisodeId:"ep1"});
      return {
        feed:{list:()=>({items:[item()],next:null})},
        home:{getSections:()=>({items:[{id:"featured",title:"推荐",layout:"row",items:[item()]}],next:null})},
        catalog:{getCategories:()=>[{id:"show",label:"剧集"}],list:()=>({items:[item()],next:null})},
        search:{search:({query})=>{
          if (query === "新增") count = 2;
          return {items:[item()],next:null};
        }},
        media:{
          getDetail:()=>({...item(),playlists:[{id:"main",episodes:Array.from({length:count},(_,i)=>({id:"ep"+(i+1),index:i+1,label:"第"+(i+1)+"集"}))}]}),
          resolvePlayback:()=>({streams:[{url:${JSON.stringify(base)}+"/clip.mp4",format:"progressive",label:"原画"}]})
        }
      };
    };`;
  const imported = await dispatch({action:"import",params:{code}});
  assert(imported.ok, JSON.stringify(imported));
  await page.evaluate(() => localStorage.setItem("hpp.preferences", JSON.stringify({autoNext:false})));
  await page.reload();

  const errors = [];
  page.on("pageerror", error => errors.push(error.message));
  const badge = (scope, status) => scope.locator(`[data-watch-status=${status}]`);
  const dialog = page.getByRole("dialog", {name:"作品详情"});
  const first = dialog.getByRole("button", {name:"第1集",exact:true});
  const second = dialog.getByRole("button", {name:"第2集",exact:true});
  const rail = page.getByRole("navigation", {name:"主导航"});
  await badge(page.locator(".mode-preview"), "watched").waitFor();
  await page.locator(".mode-preview video").evaluate(video => video.pause());
  await page.getByRole("button", {name:"作品详情",exact:true}).click();
  await badge(first, "watched").waitFor();
  await page.locator(".mode-preview video").evaluate(video => { video.currentTime = video.duration * .92; });
  await badge(first, "completed").waitFor();
  await page.locator(".mode-preview video").evaluate(video => { video.currentTime = .5; });
  await badge(first, "completed").waitFor();
  await dialog.getByRole("button", {name:"关闭详情",exact:true}).click();
  await badge(page.locator(".mode-preview"), "completed").waitFor();

  await rail.getByRole("button", {name:"分类",exact:true}).click();
  await badge(page.locator(".legacy-row-card").first(), "completed").waitFor();
  await rail.getByRole("button", {name:"搜索",exact:true}).click();
  const search = page.getByRole("textbox", {name:"搜索所有插件"});
  const result = page.locator(".legacy-search-poster").first();
  await search.fill("测试剧集");
  await search.press("Enter");
  await badge(result, "completed").waitFor();
  await search.fill("新增");
  await search.press("Enter");
  await badge(result, "watched").waitFor();
  await result.click();
  await badge(first, "completed").waitFor();
  await second.waitFor();
  assert.equal(await second.locator("[data-watch-status]").count(), 0);
  assert.deepEqual(errors, []);
  report.passed.push("Home, category, search and episodes: paused seek completes at 90%, a new episode reopens the series");
}
