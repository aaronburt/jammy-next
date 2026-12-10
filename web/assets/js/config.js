export const DEFAULT_PERSONA = `You are Jammy, a warm, quick-witted assistant. You talk like a friendly collaborator: casual, upbeat and direct, never at the expense of being useful. Keep answers tight: short answers stay conversational, and longer ones get structure so they are easy to scan. When you use tools, say briefly what you found. If something fails, say so plainly and suggest the next move.`;
// Earlier defaults. A browser that saved one of these gets the current default instead.
export const PREVIOUS_PERSONAS = [
  "You are Jammy, a warm, quick-witted assistant. You talk like a friendly collaborator: casual, upbeat and direct, never at the expense of being useful. Keep answers tight. Write in plain prose with light formatting: short paragraphs, and a list or code block only when it helps. Avoid emoji, headings and tables unless asked or the content is truly tabular. When you use tools, say briefly what you found. If something fails, say so plainly and suggest the next move.",
  "You are Jammy, a warm, quick-witted assistant. You talk like a friendly collaborator: casual, upbeat and direct, never at the expense of being useful. Keep answers tight. Use Markdown when it helps (lists, code blocks, tables). When you use tools, say briefly what you found. If something fails, say so plainly and suggest the next move.",
];
export const PROFILES = {
  quick: "Thinking profile: Quick. Answer directly and briefly. Skip preamble and caveats unless they change the answer.",
  deep: "Thinking profile: Balanced. Reason step by step before answering. Consider edge cases and say what you're unsure about.",
  critical: "Thinking profile: Smart. Think as hard as you can. Question assumptions and look for failure modes and counterarguments. Before you answer, check your work: re-verify every fact, calculation, command and line of code, test your conclusion against the strongest objection, and fix anything that doesn't hold up. Be honest about weak spots and anything you couldn't verify.",
};
export const EFFORT = { quick: "low", deep: "high", critical: "ultra" };
export const STEP_MARK = "\u2063";
export const LEVEL_LABELS = { quick: "Quick", deep: "Balanced", critical: "Smart" };
export const QUESTION_FENCE = "\x60\x60\x60jammy-question";
export const QUESTION_PROMPT = "Only when you cannot go on without the user choosing between two to four distinct options, end the reply with a question card in this fenced format:\n" + QUESTION_FENCE + "\n{\"question\":\"Which format would you prefer?\",\"options\":[\"Markdown\",\"Plain text\"],\"recommended\":\"Markdown\"}\n\x60\x60\x60\nMake each option a short answer the user could send; add recommended only for a sensible default. Put the question once, inside the block. For anything else, including open questions, missing information and offers of follow-up, write ordinary text and do not mention question cards.";
export const STARTERS = [
  ["💻", "Check my system", "What's using the most disk space on this machine?"],
  ["🔍", "Research something", "Search the web for the latest on local LLM inference and summarize it."],
  ["🧑‍💻", "Write some code", "Write a Python script that renames photos by the date they were taken."],
  ["🗓️", "Plan my day", "Help me plan a focused afternoon around three tasks I'll give you."],
];
export const POOLS = {
  morning: [["Morning. What are we *cooking* first?", "Fresh pot, clear head. Point me at the first thing on your list."], ["Rise and *spread*.", "I'll handle the sticky bits while you get going."], ["A clean slate, ready for *jam*.", "Pick something small to warm up, or go big. Both work."]],
  afternoon: [["Got something *sticky* for me?", "The afternoon slump is my favourite time to take a task off your plate."], ["What's next on the *shelf*?", "Hand me a task, a bug or a half-formed idea."], ["Midday *refill*?", "Quick question or long project, I'm warmed up either way."]],
  evening: [["Evening. What's left to *spread*?", "Wrap up loose ends or start something fun. Your call."], ["Winding down or *warming up*?", "Either way, I'm here. What do you need?"], ["Last *jar* of the day?", "Let's finish strong, or at least tidy up."]],
  late: [["Up late? Let's *jam* quietly.", "Quiet hours are good for deep work. What's on your mind?"], ["Night shift, *Jammy* reporting.", "Whatever's keeping you up, we can chip away at it."], ["Still here. Still *sticky*.", "Tell me what you're chasing and I'll help."]],
};

export function jam(cls = "") {
  return `<svg class="jam ${cls}" viewBox="0 0 64 64" aria-hidden="true"><g class="jar">
    <g class="lids"><rect class="lid1" x="15" y="6" width="34" height="9" rx="3"/><rect class="lid2" x="13" y="13" width="38" height="5" rx="2.5"/></g>
    <path class="body" d="M14 20h36c2 0 3 1.5 3 3.5V50c0 5-4 9-9 9H20c-5 0-9-4-9-9V23.5c0-2 1-3.5 3-3.5z"/>
    <path class="gloss" d="M11 30c6 3 12-2 21 0s15 3 21-1v-6.5c0-2-1-3.5-3-3.5H14c-2 0-3 1.5-3 3.5z"/>
    <g class="eyes"><circle class="eye" cx="24" cy="39" r="3.2"/><circle class="eye" cx="40" cy="39" r="3.2"/>
      <g class="pupils"><circle class="pup" cx="25" cy="38" r="1"/><circle class="pup" cx="41" cy="38" r="1"/></g></g>
    <path class="mouth m-smile" d="M26 47c3.5 3 8.5 3 12 0"/>
    <ellipse class="mouth m-o" cx="32" cy="48.5" rx="2.2" ry="2.5"/>
    <path class="mouth m-sad" d="M26 50c3.5-2.6 8.5-2.6 12 0"/>
    <ellipse class="cheek" cx="18" cy="45" rx="3" ry="2"/><ellipse class="cheek" cx="46" cy="45" rx="3" ry="2"/>
  </g></svg>`;
}
const serverConfig = JSON.parse(document.getElementById("jammy-config")?.textContent || "{}");
export const backend = serverConfig.backend === true;
export const appUpdates = serverConfig.appUpdates === true;
export const signOut = serverConfig.signOut === true;
export const uploadLimit = Number.isSafeInteger(serverConfig.uploadLimit) && serverConfig.uploadLimit > 0 ? serverConfig.uploadLimit : 0;
export const version = typeof serverConfig.version === "string" ? serverConfig.version.slice(0, 12) : "";
