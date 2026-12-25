"use strict";

const TEXTS = {
  en: {
    title: "Show that you are a person",
    intro: "Automation will be available again for 24 hours. This is a routine check, not an accusation.",
    note: "Continue only if you asked Graphite for this link. It works once and for five minutes.",
    checking: "Checking…",
    passed: "Verified. You can close this page and go back to Discord.",
    used: "This link was already used. Go back to Discord.",
    expired: "This link has expired. Send g verify to Graphite for a new one.",
    invalid: "This link is not complete. Send g verify to Graphite for a new one.",
    refused: "The check did not go through. Try again.",
    unavailable: "Verification is unavailable right now. Try again in a moment.",
    blocked: "The check could not load. Turn off content blockers for this page, then reload it.",
  },
  vi: {
    title: "Xác nhận bạn là người thật",
    intro: "Bạn sẽ dùng lại được Automation trong 24 giờ. Đây là bước kiểm tra thông thường, không phải cáo buộc.",
    note: "Chỉ tiếp tục nếu chính bạn đã xin Graphite link này. Link dùng được một lần, trong năm phút.",
    checking: "Đang kiểm tra…",
    passed: "Đã xác minh. Bạn có thể đóng trang này và quay lại Discord.",
    used: "Link này đã được dùng. Hãy quay lại Discord.",
    expired: "Link này đã hết hạn. Gửi g verify cho Graphite để lấy link mới.",
    invalid: "Link này không đầy đủ. Gửi g verify cho Graphite để lấy link mới.",
    refused: "Kiểm tra chưa thành công. Hãy thử lại.",
    unavailable: "Hiện chưa thể xác minh. Hãy thử lại sau ít phút.",
    blocked: "Không tải được bước kiểm tra. Hãy tắt trình chặn nội dung cho trang này rồi tải lại.",
  },
};

// #<challenge id>.<nonce>.<language>
const [id = "", nonce = "", wanted] = location.hash.slice(1).split(".");
const lang = wanted === "vi" ? "vi" : "en";
const text = TEXTS[lang];
const part = (name) => document.getElementById(name);

const show = (key, tone = "") => {
  part("status").textContent = text[key];
  part("status").className = tone;
};

let widget;

const finish = (key, tone) => {
  if (widget) window.turnstile.remove(widget);
  part("widget").remove();
  part("intro").remove();
  part("note").remove();
  show(key, tone);
};

const submit = async (response) => {
  show("checking");
  let outcome = "unavailable";
  try {
    const answer = await fetch("/verify", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ token: `${id}.${nonce}`, response }),
    });
    outcome = (await answer.json()).outcome;
  } catch {
    // The person sees "unavailable".
  }
  if (outcome === "passed") return finish("passed", "good");
  if (["used", "expired", "invalid"].includes(outcome)) return finish(outcome, "bad");
  show(outcome === "refused" ? "refused" : "unavailable", "bad");
  // Every Turnstile answer works once. The pause keeps an outage from becoming a loop of requests.
  setTimeout(() => window.turnstile.reset(), 5000);
};

document.documentElement.lang = lang;
document.title = `Graphite: ${text.title}`;
part("title").textContent = text.title;
part("intro").textContent = text.intro;
part("note").textContent = text.note;

if (!/^[0-9a-f-]{36}$/.test(id) || !/^[0-9a-f]{64}$/.test(nonce)) {
  finish("invalid", "bad");
} else {
  window.graphiteReady = () => {
    widget = window.turnstile.render("#widget", {
      sitekey: part("widget").dataset.siteKey,
      action: "graphite_verify",
      cData: id,
      language: lang,
      callback: submit,
      "error-callback": () => show("blocked", "bad"),
    });
  };
  const script = document.createElement("script");
  script.src = "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit&onload=graphiteReady";
  script.onerror = () => show("blocked", "bad");
  document.head.append(script);
}
