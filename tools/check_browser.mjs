import vm from "node:vm";
import { readFileSync } from "node:fs";
const assets = new URL("../assets/", import.meta.url);
const script = readFileSync(new URL("game-page.html", assets), "utf8").match(/<script>([\s\S]*?)<\/script>/)[1];
new vm.Script(script);
console.log("HTML event page: syntax valid");
// Build the screenshot-independent extraction sample. Browser DOM serialization differs from
// the source literal; inline text nodes retain document whitespace (not a page integration test).
// Decode template literal exactly as build.rs does, then compile as JavaScript.
const collectRaw = readFileSync(new URL("collect-script.mjs", assets), "utf8").split("export const collectScript = `")[1].split("`;")[0];
const collect = collectRaw.split(String.fromCharCode(92, 92)).join(String.fromCharCode(92));
const collectFn = vm.runInNewContext(collect, {
  document: {
    title: "测试主播正在直播",
    body: { innerText: "本场点赞：1.2万" },
    querySelectorAll: (sel) => sel === "img" ? [] : [
      { children: [], innerText: "甲：测试消息" },
      { children: [], innerText: "丙：关注测试" },
      { children: [], innerText: "丁：入场测试" },
    ],
  },
});
const parsed = JSON.parse(collectFn);
console.log(JSON.stringify(collect));
if (parsed.anchor !== "测试主播" || parsed.likeText !== "1.2万" || parsed.lines.length !== 3) throw Error(JSON.stringify(parsed));
console.log("DOM extractor: read-only synthetic page snapshot OK");
// 弹幕列表容器（尾部为新消息）中的礼物行应被采集，且最新行优先。
const giftFn = vm.runInNewContext(collect, {
  document: {
    title: "测试主播正在直播",
    body: { innerText: "本场点赞 2,345" },
    querySelectorAll: (sel) => {
      if (sel === "img") return [];
      if (sel === "div, ul, ol") {
        const list = {
          children: [
            { children: [], innerText: "甲：旧消息" },
            { children: [], innerText: "丙 送出了 嘉年华 x2" },
            { children: [], innerText: "乙：最新消息" },
          ],
        };
        return [list];
      }
      return [];
    },
  },
});
const giftParsed = JSON.parse(giftFn);
console.log(JSON.stringify(giftParsed));
if (giftParsed.likeText !== "2,345" || !giftParsed.lines.includes("丙 送出了 嘉年华 x2")) throw Error(JSON.stringify(giftParsed));
if (giftParsed.lines[0] !== "乙：最新消息") throw Error("newest line should come first: " + JSON.stringify(giftParsed));
console.log("DOM extractor: list container and gift line OK");
