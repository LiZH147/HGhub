import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { join } from "node:path";

export async function testSourceTags({ page, dispatch, root, output, report, rail }) {
  page.setDefaultTimeout(8000);
  const template = await readFile(join(root, "src-tauri/crates/hpp/tests/fixtures/browsing.js"), "utf8");
  const names = ["标签影院甲", "标签影院乙"];
  const ids = ["fixture.tags-0", "fixture.tags-1"];
  for (const [i, name] of names.entries()) {
    const code = template.replaceAll("__PLUGIN_ID__", ids[i]).replaceAll("__PLUGIN_NAME__", name);
    const result = await dispatch({ action: "import", params: { code } });
    assert(result.ok && result.value.status === "ready", JSON.stringify(result));
  }
  await page.reload();
  const go = name => rail.getByRole("button", { name, exact: true }).click();
  const categorySource = name => page.getByRole("navigation", { name: "分类片源" }).getByRole("button", { name, exact: true });
  const categoryTag = name => page.getByRole("navigation", { name: "按标签筛选片源" }).getByRole("button", { name, exact: true });
  const dialog = page.getByRole("dialog");
  const manage = () => page.getByRole("button", { name: "管理标签", exact: true }).click();
  const saveTags = () => dialog.getByRole("button", { name: "保存", exact: true }).click();
  const edit = name => page.getByRole("button", { name: "查看 " + name + " 的设置与日志" }).click();
  const select = page.getByRole("combobox", { name: "标签", exact: true });
  const option = name => page.getByRole("listbox", { name: "可选标签" }).getByRole("option", { name, exact: true });
  const assertCategoryActionsAligned = async () => {
    const recommendations = page.getByRole("button", { name: /^推荐分区 · / });
    const settings = page.getByRole("button", { name: "设置标签", exact: true });
    await recommendations.waitFor();
    const left = await recommendations.boundingBox();
    const right = await settings.boundingBox();
    assert(left && right && Math.abs(left.y - right.y) <= 1 && right.x >= left.x + left.width);
  };
  const readTags = () => page.evaluate(() => JSON.parse(localStorage.getItem("hpp.sourceTags")));
  const readPrefs = () => page.evaluate(() => JSON.parse(localStorage.getItem("hpp.preferences")));

  await go("分类");
  for (const name of names) await categorySource(name).waitFor();
  assert.equal(await rail.getByRole("button", { name: "标签", exact: true }).count(), 0);
  assert.equal(await categoryTag("全部").getAttribute("aria-pressed"), "true");
  await categoryTag("未分类").click();
  for (const name of names) await categorySource(name).waitFor();

  await go("插件中心");
  await manage();
  for (const name of ["常用", "电影", "空标签"]) {
    await dialog.getByLabel("新标签名称").fill(name);
    await dialog.getByRole("button", { name: "新建标签", exact: true }).click();
  }
  await saveTags();
  await edit(names[0]);
  await select.fill("常");
  assert.equal(await option("电影").count(), 0);
  assert.equal(await option("新建「常」").count(), 0);
  await select.press("ArrowDown");
  await select.press("Enter");
  await option("电影").click();
  assert.deepEqual((await readTags()).filter(tag => tag.sourceIds.includes(ids[0])).map(tag => tag.name), ["常用", "电影"]);
  await page.screenshot({ path: join(output, "source-tags-plugin-center.png"), animations: "disabled" });

  await go("分类");
  for (const name of names) await categorySource(name).waitFor();
  await categorySource(names[1]).click();
  await page.getByRole("button", { name: /标签影院乙 · 分类默认 · 0/ }).waitFor();
  await categoryTag("电影").click();
  await page.getByRole("button", { name: /标签影院甲 · 分类默认 · 0/ }).waitFor();
  assert.equal(await categorySource(names[1]).count(), 0);
  await assertCategoryActionsAligned();
  await page.screenshot({ path: join(output, "source-tags-category.png"), animations: "disabled" });
  await categoryTag("空标签").click();
  await page.getByText("此标签下没有可浏览的片源。", { exact: true }).waitFor();
  assert.equal(await page.getByRole("button", { name: "设置标签", exact: true }).count(), 0);
  await categoryTag("未分类").click();
  await categorySource(names[1]).waitFor();
  assert.equal(await categorySource(names[0]).count(), 0);
  await page.getByRole("button", { name: "设置标签", exact: true }).click();
  await page.getByRole("dialog", { name: "设置标签 · " + names[1] }).waitFor();
  await select.click();
  await option("电影").click();
  assert.deepEqual((await readTags()).find(tag => tag.name === "电影").sourceIds, ids);
  await dialog.getByRole("button", { name: "移除标签 电影" }).click();
  assert.deepEqual((await readTags()).find(tag => tag.name === "电影").sourceIds, [ids[0]]);
  await dialog.getByRole("button", { name: "完成", exact: true }).click();
  await categoryTag("全部").click();
  for (const name of names) await categorySource(name).waitFor();

  await go("设置");
  const openHomePicker = () => page.getByRole("button", { name: /首页播放片源/ }).click();
  await openHomePicker();
  const homeTag = dialog.getByLabel("按标签快速选源", { exact: true });
  await homeTag.selectOption({ label: "空标签" });
  assert.equal(await dialog.getByRole("button", { name: "选中此标签的片源" }).isEnabled(), false);
  await homeTag.selectOption({ label: "常用" });
  await dialog.getByRole("button", { name: "选中此标签的片源" }).click();
  assert.equal(await dialog.getByRole("checkbox", { name: new RegExp(names[0]) }).isChecked(), true);
  assert.equal(await dialog.getByRole("checkbox", { name: new RegExp(names[1]) }).isChecked(), false);
  await page.screenshot({ path: join(output, "source-tags-home-picker.png"), animations: "disabled" });
  await dialog.getByRole("button", { name: "保存选择" }).click();
  await dialog.waitFor({ state: "hidden" });
  assert.equal((await readPrefs()).homeMode, "multiple");
  assert.deepEqual((await readPrefs()).homeIds, [ids[0]]);

  await go("插件中心");
  await edit(names[0]);
  await page.getByRole("button", { name: "移除标签 常用" }).click();
  await manage();
  await dialog.getByLabel("电影 · 标签名称").fill("影视");
  await dialog.getByRole("button", { name: "常用 · 删除标签" }).click();
  await saveTags();

  await page.reload();
  await go("设置");
  await openHomePicker();
  assert.equal(await dialog.getByRole("checkbox", { name: new RegExp(names[0]) }).isChecked(), true);
  assert.equal(await dialog.getByRole("checkbox", { name: new RegExp(names[1]) }).isChecked(), false);
  await dialog.getByRole("button", { name: "关闭片源选择" }).click();
  await go("分类");
  await categoryTag("影视").click();
  await categorySource(names[0]).waitFor();

  await page.addInitScript(() => Object.defineProperty(navigator, "userAgent", { get: () => "Mozilla/5.0 (Linux; Android 15)" }));
  await page.setViewportSize({ width: 390, height: 844 });
  await page.reload();
  assert.equal(await page.getByRole("button", { name: "标签", exact: true }).count(), 0);
  await page.getByRole("button", { name: "分类", exact: true }).click();
  await categoryTag("影视").click();
  await categorySource(names[0]).waitFor();
  assert.equal(await categorySource(names[1]).count(), 0);
  await assertCategoryActionsAligned();
  await page.screenshot({ path: join(output, "source-tags-mobile.png"), animations: "disabled" });
  report.passed.push("Tag management and assignments, category editing and filtering, concrete home selections and mobile navigation use production UI");
}
