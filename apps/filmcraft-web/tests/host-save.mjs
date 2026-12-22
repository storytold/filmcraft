// Saves in a page that hosts the app. Runs in page host mode (`data-host="page"` on the canvas, packaging/web/README.md).
// - Save As says so (`saveAs: true`) once the page has the project too, and a Save of that project does not (#6775).
//   A copy never does.
// - The page opens another project between a project's first save and the hand-over of the saved file: the page still
//   gets the saved project, as its document (`saveAs: true`).
export async function checkHostSave({ send, evaluate, navigate, url }) {
  const report = { gates: {}, cases: [] };
  // The app looks for `data-host` when it starts, from a module script: after the document is parsed, so after this.
  const { identifier } = await send("Page.addScriptToEvaluateOnNewDocument", {
    source: `addEventListener("readystatechange", () => {
      const canvas = document.getElementById("filmcraft_canvas");
      if (document.readyState !== "interactive" || !canvas) return;
      canvas.dataset.host = "page";
      window.__saves = [];
      canvas.addEventListener("filmcraft:save", (e) => window.__saves.push({ name: e.detail.name, saveAs: e.detail.saveAs, text: new TextDecoder().decode(e.detail.bytes) }));
    }, true);`,
  });
  try {
    await navigate(url);
    await evaluate('filmcraft.execute("file.newProject", {name: "Incoming"})');
    await evaluate('filmcraft.execute("file.newBin", {name: "Incoming bin"})');
    await evaluate('filmcraft.execute("file.saveAs", {path: "/projects/Incoming source.fcproj"})');
    await evaluate('(async () => { window.__incoming = (await filmcraft.readFile("/projects/Incoming source.fcproj")).slice(); })()');
    // What the page hears of each way to save, one after the other. In a browser Save As asks for no name.
    const menu = (id) => `filmcraft.request("ui.menu.invoke", {id: ${JSON.stringify(id)}})`;
    const saveOnClosing = `await filmcraft.execute("file.newBin", {name: "Late bin"}); await ${menu("file.closeProject")};
      await filmcraft.request("ui.dialog.confirm", {dialog: "top", choice: "save"})`;
    const reel = (saveAs) => ["Reel.fcproj", saveAs];
    for (const [key, run, expected] of [
      ["firstSave", `await filmcraft.execute("file.newProject", {name: "Reel"}); await ${menu("file.save")}`, [reel(true)]],
      ["save", `await ${menu("file.save")}`, [reel(false)]],
      ["saveAsAgain", `await ${menu("file.saveAs")}`, [reel(true)]],
      ["saveAfterSaveAs", `await ${menu("file.save")}`, [reel(false)]],
      ["saveAndSaveAsInOneFrame", `await Promise.all([${menu("file.save")}, ${menu("file.saveAs")}])`, [reel(false), reel(true)]],
      ["saveOnClosing", saveOnClosing, [reel(false)]],
      // the page has another project
      ["saveOnClosingUnknown", `await filmcraft.execute("file.open", {path: "/projects/Incoming source.fcproj"}); ${saveOnClosing}`, [["Incoming source.fcproj", true]]],
      ["newProjectAtPath", `await filmcraft.execute("file.newProject", {path: "/projects/Fresh.fcproj"})`, [["Fresh.fcproj", true]]],
      // and has another one again
      ["copyOverItsOwnFile", `await filmcraft.execute("file.open", {path: "/projects/Incoming source.fcproj"});
        await filmcraft.execute("file.saveCopy", {path: "/projects/Incoming source.fcproj"})`, [["Incoming source.fcproj", false]]],
    ]) {
      const heard = await evaluate(`(async () => {
        window.__saves.length = 0;
        ${run};
        const deadline = performance.now() + 30000;
        while (window.__saves.length < ${expected.length} && performance.now() < deadline) await new Promise(requestAnimationFrame);
        return window.__saves.map((s) => [s.name, s.saveAs]);
      })()`);
      report.cases.push({ key, heard });
      report.gates[key] = JSON.stringify(heard) === JSON.stringify(expected);
    }
    // Both files go to one path within a frame, and each arrives with the content it was saved with.
    const contents = await evaluate(`(async () => {
      window.__saves.length = 0;
      await Promise.all([${menu("file.save")}, filmcraft.execute("file.newBin", {name: "Later bin"}), ${menu("file.saveAs")}]);
      const deadline = performance.now() + 30000;
      while (window.__saves.length < 2 && performance.now() < deadline) await new Promise(requestAnimationFrame);
      return window.__saves.map((s) => s.text.includes("Later bin"));
    })()`);
    report.cases.push({ key: "contentsInOneFrame", withLaterBin: contents });
    report.gates.contentsInOneFrame = JSON.stringify(contents) === JSON.stringify([false, true]);
    for (const [key, project, incoming] of [["sameName", "Cut", "Cut"], ["otherName", "Edit", "Trailer"]]) {
      await evaluate(`filmcraft.execute("file.newProject", {name: ${JSON.stringify(project)}})`);
      await evaluate('filmcraft.execute("file.newBin", {name: "Saved bin"})');
      await evaluate('filmcraft.request("ui.menu.invoke", {id: "file.closeProject"})');
      const seen = await evaluate(`(async () => {
        window.__saves.length = 0;
        const answered = filmcraft.request("ui.dialog.confirm", {dialog: "top", choice: "save"});
        const deadline = performance.now() + 30000;
        while (!filmcraft.files().some((f) => f.path === ${JSON.stringify(`/projects/${project}.fcproj`)})) {
          if (performance.now() > deadline) throw new Error("the prompt saved nothing");
          await new Promise(requestAnimationFrame);
        }
        const savesBefore = window.__saves.length;
        document.getElementById("filmcraft_canvas").dispatchEvent(new CustomEvent("filmcraft:open", {detail: {name: ${JSON.stringify(`${incoming}.fcproj`)}, bytes: window.__incoming}}));
        await answered;
        while (!JSON.stringify(await filmcraft.execute("project.inspect")).includes("Incoming bin") || !window.__saves.length) {
          if (performance.now() > deadline) throw new Error("the page's project never opened, or nothing was saved");
          await new Promise(requestAnimationFrame);
        }
        return {savesBefore, saves: window.__saves.map((s) => ({name: s.name, saveAs: s.saveAs, saved: s.text.includes("Saved bin"), incoming: s.text.includes("Incoming bin")}))};
      })()`);
      report.cases.push({ key, ...seen });
      // opened in time to be mistaken for the save: otherwise this shows nothing
      report.gates[`${key}Between`] = seen.savesBefore === 0;
      const [save] = seen.saves;
      report.gates[`${key}Bytes`] = seen.saves.length === 1 && save.name === `${project}.fcproj` && save.saved && !save.incoming;
      report.gates[`${key}SaveAs`] = save.saveAs === true;
    }
  } finally {
    await send("Page.removeScriptToEvaluateOnNewDocument", { identifier });
  }
  report.ok = Object.values(report.gates).every(Boolean);
  return report;
}
