// The preview backend keeps several projects apart, as the app does.
import { expect, test } from "vitest";

import { memoryBackend, projectName } from "../src/backend";

test("projects keep their own notes across switching and closing", async () => {
  const backend = memoryBackend([{ title: "First", myst: { type: "root", children: [] } }]);
  const first = (await backend.openLastProject())!;
  const second = (await backend.createProject())!;
  expect(second.documents).toEqual([]);
  await backend.createDocument("Second");

  const back = await backend.openProjectAt(first.path);
  expect(back.documents.map((d) => d.title)).toEqual(["First"]);
  expect((await backend.recentProjects()).map((r) => r.name)).toEqual([first.name, second.name]);

  await backend.closeProject();
  expect(await backend.openLastProject()).toBeNull();
  const again = await backend.openProjectAt(second.path);
  expect(again.documents.map((d) => d.title)).toEqual(["Second"]);
  expect(again.version).toBe(1);
  await expect(backend.openProjectAt("nowhere")).rejects.toThrow("does not exist");
});

test("a project is named after its file", () => {
  expect(projectName("/Users/ada/My thesis.lv")).toBe("My thesis");
  expect(projectName("C:\\notes\\Thesis.LV")).toBe("Thesis");
});
