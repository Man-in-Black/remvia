// Client-Login per Gerätecode bestätigen.

import { $, api, renderTopbar, requireLogin, toast } from "./common.js";

await renderTopbar("");
await requireLogin();

const code = new URLSearchParams(location.search).get("code") ?? "";
$("code").value = code;

async function showLabel() {
  const c = $("code").value.trim();
  if (c.length < 9) return;
  try {
    const res = await api(`/api/client/code/${encodeURIComponent(c)}`);
    $("label").textContent = res.label ? `Anfrage von: ${res.label}` : "Anfrage gefunden.";
    $("label").hidden = false;
  } catch (e) {
    $("label").textContent = e.message;
    $("label").hidden = false;
  }
}
$("code").addEventListener("change", showLabel);
showLabel();

$("link-form").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    await api("/api/client/approve", { method: "POST", body: { user_code: $("code").value.trim() } });
    $("link-form").hidden = true;
    $("done").hidden = false;
  } catch (err) {
    toast(err.message, "error");
  }
});
