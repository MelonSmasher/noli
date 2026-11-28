<script lang="ts">
  import { flushSync, onMount, setContext, tick, untrack } from "svelte";
  import { SvelteMap, SvelteSet } from "svelte/reactivity";
  import { TurnPresentationProjector, foldCause, foldLabel, formatDuration, liveActivity, mergeWorkLogs, subagentCards, subagentProjection, answerText, entryTimes, type FindMatch, type TimelineRow, type TurnPresentation } from "@melonsmasher/noli-presentation/timeline";
  import { store, THIS_DEVICE } from "$lib/store.svelte";
  import { clockTime, relativeTime } from "$lib/format";
  import { liveMotion } from "$lib/live-motion";
  import { secondClock } from "$lib/second-clock.svelte";
  import OmpProgress from "./OmpProgress.svelte";
  import ThinkingEffort from "./ThinkingEffort.svelte";
  import WorkLogRow from "./WorkLogRow.svelte";
  import { provideSurfaceVisibility } from "$lib/surface";
  import TimelineItemView from "./TimelineItemView.svelte";
  import StreamDraftView from "./StreamDraftView.svelte";
  import ActivityDrawer from "./ActivityDrawer.svelte";
  import { deriveDurableConversation, type DurableConversation, type GroupedConversationRow, findMatches, type ConversationItem, deriveHistoricalProjection, updateHistoricalProjection, applyProjectedLive, type HistoricalProjection } from "@melonsmasher/noli-presentation/timeline";
  import AgentMessageThread from "./AgentMessageThread.svelte";
  import Composer from "./Composer.svelte";
  import NewThreadWorkspace from "./NewThreadWorkspace.svelte";
  import Skeleton from "./loading/Skeleton.svelte";
  import StateMessage from "./loading/StateMessage.svelte";
  import ConversationRows from "./ConversationRows.svelte";
  import TimelineNavigation from "./TimelineNavigation.svelte";
  import { EMPTY_NAVIGATION, unloadedTurns, type TurnNavigation } from "$lib/turn-navigation";
  import Icon from "./Icon.svelte";
  import NoliLogo from "./brand/NoliLogo.svelte";
  import { appearance } from "$lib/appearance.svelte";
  import type { Snippet } from "svelte";
  import type { ChildComposer } from "$lib/child-conversation";
  import { CONTEXT_SOURCE_EVENT } from "$lib/context-navigation";
  import type { ContextReference } from "@melonsmasher/noli-presentation/composer";
  import { subagents } from "$lib/subagents.svelte";
  import SubagentCard from "./SubagentCard.svelte";
  import SubagentGroupCard from "./SubagentGroupCard.svelte";
  import AttachmentDownload from "./AttachmentDownload.svelte";
  import { ATTACHMENT_NAVIGATION } from "$lib/attachment-navigation";
  import type { Attachment, AttachmentNavigation } from "$lib/attachment-navigation";
  let { sessionDock, visible = true, child = null, childItems = [], childHeader, childStatus, onChildScroll, childJump, onChildJump }: {
    sessionDock?: Snippet; visible?: boolean; child?: ChildComposer | null; childItems?: ConversationItem[]; childHeader?: Snippet; childStatus?: Snippet;
    onChildScroll?: (atBottom: boolean) => void;
    childJump?: boolean; onChildJump?: () => void;
  } = $props();
  provideSurfaceVisibility(() => visible);


  let scroller = $state<HTMLDivElement | null>(null);
  let atBottom = $state(true);
  let navigation = $state.raw<TurnNavigation>(EMPTY_NAVIGATION);
  let loadingHistory = $state(false);
  let composer = $state<Composer | null>(null);

  const open = $derived(store.open);
  // Width belongs to the viewing machine, never the conversation's host.
  const chatWidth = $derived(store.settings[THIS_DEVICE]?.chat_width ?? "comfortable");
  $effect(() => store.watchSettings(THIS_DEVICE));
  const view = $derived(open?.view ?? null);
  const items = $derived(child ? childItems : store.timeline);
  // Live drafts and tools belong to the current conversation only.
  const drafts = $derived(child || view ? [] : (open?.drafts ?? []));
  const runningTools = $derived(child || view ? [] : (open?.snapshot.live.running_tools ?? []));
  const olderBefore = $derived(view ? view.before : (open?.snapshot.before ?? null));
  const olderLoading = $derived(view ? view.loading : (open?.loadingOlder ?? false));
  const canBranch = $derived(!child && store.can("branch") && !(open?.branching ?? false) && !["starting", "running", "waiting", "settling", "needs_input"].includes(store.openSummary?.activity ?? "idle"));
  let branchPoint = $state.raw<ConversationItem | null>(null);
  let branchOwner = $state<string | null>(null);
  let attachment = $state.raw<{ body: Attachment; machineId: string; threadId: string } | null>(null);
  let attachmentDownloading = $state(false);
  let attachmentNotice = $state("");
  let branchAction = $state<HTMLButtonElement>();
  let attachmentPanel = $state<HTMLElement>();
  const attachmentActions: AttachmentNavigation = {
    async openAttachment(body, machineId, threadId) {
      const sameAttachment = attachment?.machineId === machineId && attachment.threadId === threadId && attachment.body.attachment_id === body.attachment_id;
      if (attachment && attachmentDownloading && !sameAttachment) {
        attachmentNotice = `Finish or cancel the download of ${attachment.body.name} before opening another attachment.`;
      } else {
        attachmentNotice = "";
        attachment = { body, machineId, threadId };
      }
      await tick();
      attachmentPanel?.focus();
    },
  };
  setContext(ATTACHMENT_NAVIGATION, attachmentActions);
  // Decisions belong to this conversation, never the next selected thread.
  $effect(() => {
    conversationKey;
    branchPoint = null;
    branchOwner = null;
    turnRequest = null;
    closeAttachment();
  });
  function closeAttachment() {
    attachment = null;
    attachmentDownloading = false;
    attachmentNotice = "";
  }
  async function openBranch(item: ConversationItem) {
    branchPoint = item;
    branchOwner = conversationKey;
    await tick();
    branchAction?.focus();
  }
  function branchHere() {
    if (!canBranch || view || branchOwner !== conversationKey || !branchPoint?.entry_id) return;
    const entryId = branchPoint.entry_id;
    branchPoint = null;
    void store.branch(entryId);
  }


  // Session setup alone does not count as a first message. Any transcript or
  // live output keeps existing conversations in their normal, docked layout.
  const welcoming = $derived(!child && !view && !store.openReadOnly && (!!open || !!store.pendingChat)
    && !store.pendingChat?.setup && items.length === 0 && drafts.length === 0 && runningTools.length === 0 && !olderBefore);
  const generalGreetings = [
    "Hello! What shall we get into?",
    "Welcome back. Bring your weirdest question.",
    "Hey there. What’s the big idea?",
    "Your curiosity has entered the chat.",
    "Hello, human with a plan. Or half a plan.",
    "What are we figuring out together?",
    "A blank canvas. No artistic license required.",
    "Welcome! The drawing board is all yours.",
    "Let’s make something worth opening another tab for.",
    "Got a question with a question inside it?",
    "Hello! Untidy ideas welcome.",
    "Pull up a chair and a possibility.",
    "What shall we take apart and understand?",
    "Welcome to the reasonably organized brainstorm.",
    "A fresh chat. A suspicious number of possibilities.",
    "Let’s see where your curiosity takes us.",
    "Hello, captain of the next small adventure.",
    "What’s on the agenda, besides opening tabs?",
    "Bring the idea. We’ll find the starting point.",
    "Ready when you are. Dramatic entrance optional.",
    "What would you like to make less mysterious?",
    "Hello! Your rough draft has friends here.",
    "Let’s give that question a proper look.",
    "Welcome. No icebreaker games, I promise.",
    "What’s the thing you keep meaning to try?",
    "A little curiosity can go a long way.",
    "Hello from the other side of the text box.",
    "Your next experiment doesn’t need a lab coat.",
    "What shall we rescue from the someday pile?",
    "Welcome aboard. The map is still being drawn.",
    "Got an idea that refuses to sit still?",
    "Let’s turn a vague notion into a first step.",
    "Hello! Big questions fit in this little box.",
    "What’s the puzzle behind the puzzle?",
    "A fresh conversation, minus the small talk tax.",
    "What would you build if the blank page blinked first?",
    "Welcome to your idea’s unofficial headquarters.",
    "Let’s find the useful bit in that brain spaghetti.",
    "Hello, collector of interesting problems.",
    "What’s worth a little detective work?",
    "Bring your what-ifs. Leave the perfect wording.",
    "A new chat with excellent elbow room.",
    "What shall we coax out of the maybe pile?",
    "Hello! Let’s follow the interesting bit.",
    "Ideas welcome. Assembly instructions optional.",
    "What’s one thing you’d like to understand better?",
    "Welcome to the land of editable first attempts.",
    "Let’s put that thought somewhere it can stretch.",
    "Hello, architect of things not built yet.",
    "Which rabbit hole gets a safety rope?",
    "What’s knocking around in your mental toolbox?",
    "A new page. Same excellent curiosity.",
    "Let’s make the complicated bit a little clearer.",
    "Welcome! There’s no minimum size for an idea.",
    "What would you like to poke with a metaphorical stick?",
    "Hello, brave opener of blank text boxes.",
    "Got a plan scribbled on an imaginary napkin?",
    "Let’s start wherever the thread is loose.",
    "What’s your next ‘I wonder if’?",
    "Welcome. The brainstorm has no dress code.",
    "Hello! What needs a second pair of eyes?",
    "Your idea called. It wants a little attention.",
    "What shall we make room for?",
    "Let’s find a handle on that slippery thought.",
    "A fresh start, without the motivational poster.",
    "Welcome to a conversation with room for detours.",
    "What would make your to-do list less intimidating?",
    "Hello, navigator of the not-yet-obvious.",
    "Bring a question. We can unpack it together.",
    "What’s the smallest useful place to begin?",
    "Let’s get that idea out of its packaging.",
    "Welcome! Even the oddly specific questions belong.",
    "Hello from your idea’s landing pad.",
    "What’s the next thing you’d like to try?",
    "A little less staring at the problem, perhaps?",
    "Let’s sort the interesting from the tangled.",
    "What shall we put under the magnifying glass?",
    "Welcome. Wild guesses can sit beside careful plans.",
    "Hello! The first sentence can be the messy one.",
    "Got something that needs fewer moving parts?",
    "What are we adding to the world?",
    "Let’s take your idea for a test drive.",
    "Welcome to the workshop without the sawdust.",
    "Hello, keeper of the ‘might be useful’ pile.",
    "What’s been waiting for a fresh perspective?",
    "A tiny question can open a surprisingly large door.",
    "Let’s turn that mental bookmark into a conversation.",
    "What’s the challenge hiding behind ‘just a quick thing’?",
    "Welcome! Curiosity doesn’t need an appointment.",
    "Hello, maker of wonderfully specific requests.",
    "Hello! To err is human. To debug is our next move.",
    "Welcome. The crystal ball predicts an interesting question.",
    "Your fortune: a small experiment may lead somewhere good.",
    "Hello! Let’s give that obstacle a plot twist.",
    "Welcome aboard. Creeping and soaring are both valid speeds.",
    "Hello! The pod bay doors are open for your ideas.",
    "Your fortune: unexpected clarity is hiding in a follow-up question.",
    "Welcome. This learning experience comes with a text box.",
    "Hello! We’ve checked the loop. Now for the loopholes.",
    "Your fortune: a vivid imagination meets a blank canvas.",
    "Hello! What’s waiting just beyond the obvious answer?",
    "Welcome. Bring the idea you nearly talked yourself out of.",
    "Let’s put a little traction under that thought.",
    "What shall we discover by asking one more question?",
    "Hello, honorary member of the curiosity committee.",
    "Your fortune: the next useful clue may be a typo.",
    "Welcome! The suggestion box is unusually spacious.",
    "What’s ready to graduate from doodle to prototype?",
    "Let’s find the beginning hiding in the middle.",
    "Hello! There’s room here for a gloriously niche obsession.",
    "What shall we bring into sharper focus?",
    "Welcome to the brainstorming department. You’re the department.",
    "Let’s see what happens when we tug this idea gently.",
    "Got a theory that could use a friendly interrogation?",
    "Hello! No question is required to arrive fully assembled.",
    "Your fortune: a stubborn problem meets a fresh approach.",
    "What’s rattling in the box marked ‘potentially brilliant’?",
    "Welcome. The imaginary whiteboard has fresh markers.",
    "Let’s trade a little confusion for a little direction.",
    "Hello, instigator of interesting possibilities.",
    "Which assumption shall we politely bother?",
    "Bring the ambition. We’ll start with a manageable piece.",
    "Welcome! Your side quest has a parking spot.",
    "What shall we learn by making a small mess?",
    "Hello! The curiosity engine is accepting passengers.",
    "Your fortune: a good question outlives a confident guess.",
    "Let’s give the overlooked detail its moment.",
    "What deserves a page in your imaginary field guide?",
    "Welcome to the place between ‘hmm’ and ‘aha’.",
    "Hello! Let’s make the unknown a little more familiar.",
    "Got a project with more question marks than punctuation?",
    "What shall we try before declaring it impossible?",
    "Welcome. There’s plenty of room off the beaten path.",
    "Let’s find the signal in your idea static.",
    "Hello, curator of unfinished masterpieces.",
    "Your fortune: progress may arrive disguised as a rough draft.",
    "What’s the idea behind the idea behind the idea?",
    "Welcome! The first step doesn’t have to be impressive.",
    "Let’s give that mental knot a little slack.",
    "Hello! What would you like to see working?",
    "Which possibility should we let out of the box?",
    "Bring your curiosity. The imaginary snacks are complimentary.",
    "Welcome to a fresh attempt with no prior paperwork.",
    "What shall we make easier for your future self?",
    "Hello, chief investigator of ‘that’s strange’.",
    "Your fortune: the simple solution might be worth trying first.",
    "Let’s take the scenic route to a useful answer.",
    "What’s the next piece of your personal jigsaw?",
    "Welcome! This blank space has excellent potential.",
    "Hello. Shall we turn a question mark into a starting point?",
    "Hello! What’s the next stop on your curiosity tour?",
    "Welcome. Your idea doesn’t need a permission slip.",
    "Let’s see what’s hiding beneath the first guess.",
    "What would you like to turn from puzzling to practical?",
    "Hello, proprietor of a very interesting imagination.",
    "Your fortune: an unexpected connection earns its keep.",
    "Welcome! We can start with the part you do know.",
    "What’s in the folder labeled ‘hear me out’?",
    "Let’s turn that wandering thought into a useful trail.",
    "Hello! The next question is yours to invent.",
    "What shall we rebuild with the benefit of hindsight?",
    "Welcome to the unofficial office of figuring things out.",
    "Let’s open the box without losing the instructions.",
    "Got an interesting problem wearing a boring disguise?",
    "Hello! Your curiosity has right of way.",
    "Your fortune: a detour reveals a better starting point.",
    "What’s worth moving from the margins to the main page?",
    "Welcome. The idea buffet is open to unusual combinations.",
    "Let’s give that possibility a fair hearing.",
    "Hello, author of whatever happens next.",
  ];
  const threadKey = $derived(store.composerKey);
  const greeting = $derived.by(() => {
    threadKey; // Choose once per opened thread, not on draft or session updates.
    const hour = new Date().getHours();
    const phrases = hour < 5 ? [
      "Working late? Let’s make it worth it.",
      "Quiet hours. Bright ideas.",
      "One more idea before lights out?",
      "The world’s asleep. What’s on your mind?",
      "A little moonlight, a little momentum.",
      "Night owl mode. What shall we build?",
      "Past midnight. Still full of ideas.",
      "The stars are out. What are we dreaming up?",
      "A quiet night for a clever little fix.",
      "Hello, fellow night owl.",
      "Your idea didn’t check the clock. Fair enough.",
      "Less bustle. More building.",
      "An after-hours adventure?",
      "Let’s untangle that midnight thought.",
      "Early bird or night owl? Either way, welcome.",
      "Something keeping your curiosity awake?",
      "Hello from the quiet side of the clock.",
      "A starlit canvas for your next idea.",
      "What’s rattling around in that night-owl brain?",
      "Moon’s up. Sketchbook’s open.",
      "Welcome to the hush between days.",
      "A curious thought in the wee hours?",
      "The city’s quiet. Your imagination has the floor.",
      "A little constellation of possibilities.",
      "What’s taking shape in the dark?",
      "Hello, midnight inventor.",
      "A soft glow and a fresh question.",
      "Nighttime is quite the idea collector.",
      "Which thread of thought shall we follow?",
      "Got a spark in all this stillness?",
      "Welcome to the moonlit workshop.",
      "A tiny experiment under a big sky?",
      "What’s your imagination whispering?",
      "The wee hours have their own kind of hello.",
      "A nocturnal noodle-scratcher?",
      "Stars overhead. Possibilities right here.",
      "What brought your curiosity out tonight?",
      "A quiet hello to a lively idea.",
      "Blank page, dark sky, your move.",
      "A little spark between midnight and morning.",
      "Hello, explorer of the small hours.",
      "What’s glowing on your mental drawing board?",
      "Night-owl headquarters. Welcome aboard.",
      "A hushed hour for a playful thought.",
      "Your moonlight musings have a place here.",
      "What’s the plot twist in tonight’s thinking?",
      "A little wonder while the streets are quiet.",
      "Welcome to this pocket of nighttime.",
      "A thought with stars in its pockets?",
      "What shall we doodle in the margins of the night?",
    ] : hour < 12 ? [
      "Good morning. What shall we build?",
      "Fresh day. Fresh ideas.",
      "Coffee optional. Curiosity encouraged.",
      "Morning! Let’s get something good going.",
      "A fresh start for your next big idea.",
      "Rise, shine, and ship something.",
      "Morning light. Blank canvas.",
      "What’s brewing besides the coffee?",
      "Good morning. Let’s start with the fun part.",
      "A new day, a new rabbit hole.",
      "First idea of the day? Let’s hear it.",
      "Today’s possibilities are looking good.",
      "Bring your coffee. I’ll bring the curiosity.",
      "A small win before lunch?",
      "Morning! What are we tinkering with?",
      "Let’s turn that shower thought into something.",
      "Morning! What’s on your idea menu?",
      "Sunlight and a little room to experiment.",
      "A bright hello to your curious brain.",
      "What’s the first puzzle on the table?",
      "New morning, open notebook.",
      "A dash of imagination with breakfast?",
      "Hello, early inspiration.",
      "What idea popped up with the toast?",
      "Morning’s here. Pick a thread of curiosity.",
      "A sunny spot for a rough sketch.",
      "What’s catching your eye this morning?",
      "The kettle’s humming. What are you thinking?",
      "A fresh page before the day gets chatty.",
      "Morning! Bring the half-formed thought too.",
      "An interesting question with your first sip?",
      "What shall we put on today’s drawing board?",
      "Hello to a day with room for surprises.",
      "A little tinkering in the morning light.",
      "Got an idea fresh from the pillow?",
      "Breakfast for the imagination?",
      "Morning! Which possibility looks interesting?",
      "A new day to poke at an old puzzle.",
      "What’s sprouting in your idea garden?",
      "Sun’s up. Curiosity’s invited.",
      "Hello, maker of morning plans.",
      "A small experiment to greet the day?",
      "What would you like to try before lunch?",
      "A little wonder alongside the morning routine.",
      "Morning! There’s room here for a wild guess.",
      "What’s the headline in your imagination today?",
      "Open curtains. Open questions.",
      "A fresh hello, no alarm required.",
      "What’s on your breakfast napkin sketch?",
      "The day is young. Which idea shall we meet?",
    ] : hour < 17 ? [
      "Good afternoon. What’s the plan?",
      "Let’s give that idea some legs.",
      "A little afternoon momentum?",
      "Big idea or tiny fix? I’m in.",
      "What shall we make happen today?",
      "Your next good idea starts here.",
      "An idea worth skipping the afternoon slump for?",
      "Hello again, possibility.",
      "A tiny tweak or a whole new adventure?",
      "Let’s turn ‘what if’ into ‘there it is’.",
      "Your afternoon side quest awaits.",
      "Got a puzzle? Let’s find the corners.",
      "A good time to make something better.",
      "What’s been on your mental sticky note?",
      "Let’s put some wind in that idea’s sails.",
      "Fresh eyes for your next challenge.",
      "Afternoon! What’s caught your curiosity?",
      "A fresh angle for the middle of the day.",
      "What’s doodled in the margin of your afternoon?",
      "Hello from the sunny side of lunch.",
      "An afternoon experiment sounds interesting.",
      "What puzzle shall we spread out on the table?",
      "A little room for a midday brainstorm.",
      "Afternoon! Bring your interesting loose ends.",
      "Which idea gets a seat by the window?",
      "A playful detour through today’s possibilities.",
      "What’s your curiosity circling back to?",
      "Hello, post-lunch imagination.",
      "A sketch, a question, or something unexpected?",
      "The afternoon has room for a plot twist.",
      "What’s waiting in your idea pile?",
      "A little thinking outside the lunchbox.",
      "Afternoon light, different perspective.",
      "Which loose thread looks fun to pull?",
      "A fresh question for your tea break?",
      "What’s taking shape on your scratch pad?",
      "Hello to the idea you almost forgot.",
      "A midday spark with somewhere to go.",
      "Afternoon! What would you like to explore?",
      "Got a hunch worth a closer look?",
      "A sunny little corner for your next sketch.",
      "What’s the most interesting thing on your list?",
      "A thought experiment with your afternoon tea?",
      "Which possibility gets the pencil first?",
      "Welcome to a little afternoon elbow room.",
      "What’s the question behind that sticky note?",
      "An afternoon hello to your inner inventor.",
      "Something curious between lunch and sunset?",
      "Got an idea with a few delightful wrinkles?",
      "A new angle on the day’s puzzle?",
    ] : hour < 22 ? [
      "Good evening. What’s on your mind?",
      "Winding down, or building up?",
      "An evening well spent starts with an idea.",
      "Let’s make a little more progress.",
      "Got a side quest for tonight?",
      "Evening inspiration? Let’s follow it.",
      "Evening! What shall we tinker with?",
      "A little creativity after hours.",
      "The day’s not out of possibilities yet.",
      "A cozy evening for an interesting problem.",
      "What idea followed you home?",
      "Let’s give that back-burner idea a turn.",
      "Sunset outside. A fresh start here.",
      "Something fun before you call it a night?",
      "One more chapter in today’s adventure.",
      "An evening side project? Pull up a chair.",
      "Evening! Pull up a thought.",
      "A warm lamp and an open question.",
      "What’s on tonight’s idea menu?",
      "Hello from the golden-hour workshop.",
      "An interesting thought over an evening cuppa?",
      "The sky’s changing colors. What’s taking shape here?",
      "A little room for your sunset brainstorm.",
      "What’s your imagination up to this evening?",
      "Welcome to the cozy corner of possibility.",
      "A dinner-table doodle worth exploring?",
      "Evening light suits a fresh perspective.",
      "Which idea shall we invite in tonight?",
      "A question with a little twilight sparkle?",
      "Hello, after-dinner curiosity.",
      "What’s simmering on your creative back burner?",
      "A comfortable chair for an adventurous thought.",
      "Evening! Got something delightfully odd to try?",
      "What caught your imagination today?",
      "A sunset sketch or a brand-new question?",
      "The lamps are on. The canvas is yours.",
      "A little tinkering as the shadows stretch.",
      "What’s tucked inside your evening notebook?",
      "Hello to the idea that tagged along all day.",
      "A quiet corner for a lively brainstorm.",
      "Which possibility pairs well with tonight?",
      "An evening stroll through an interesting problem?",
      "What’s the fun part of tonight’s puzzle?",
      "A little imagination with the porch light on.",
      "Evening! Your rough sketches are welcome here.",
      "Got a thought to set beside your tea?",
      "A fresh page as the daylight fades.",
      "What’s twinkling on your idea horizon?",
      "Hello from this side of sunset.",
      "An evening experiment, just for curiosity’s sake?",
    ] : [
      "Working late? Let’s keep it simple.",
      "One last spark before calling it a day?",
      "Late-night ideas welcome.",
      "Small hours. Big possibilities.",
      "The night shift has entered the chat.",
      "Still curious? You’re in good company.",
      "The clock says late. The idea says hello.",
      "A little tinkering under the moon.",
      "Pajamas welcome. Ideas encouraged.",
      "Let’s catch that thought before it wanders off.",
      "A quiet moment for a curious mind.",
      "Got a bedtime brainwave?",
      "Tomorrow’s idea arrived a little early.",
      "One small fix, then sweet dreams?",
      "A midnight snack for your curiosity.",
      "No rush. What’s on your mind tonight?",
      "Hello, lamplight thinker.",
      "A little spark in the late-evening quiet.",
      "What’s on your pajama-pocket notepad?",
      "The moon has company tonight.",
      "A soft landing for your wandering thought.",
      "Nighttime notebook open. What goes on the page?",
      "A late hello to a fresh idea.",
      "What’s bubbling up in the quiet?",
      "A small mystery by the bedside lamp?",
      "Welcome to the slipper-friendly workshop.",
      "Got a thought with a little moon dust on it?",
      "The evening’s quieter. The canvas is still open.",
      "A cozy nook for your curious question.",
      "What’s the story behind tonight’s brainwave?",
      "A little moonlit sketching?",
      "Hello to your not-quite-bedtime idea.",
      "What’s wandering through your imagination tonight?",
      "A curious little detour in the lamplight.",
      "Late evening, open-ended question.",
      "What’s tucked into the corner of your thoughts?",
      "A warm mug and a wonderfully odd idea?",
      "Welcome to the quieter end of the day.",
      "Which thought is waving hello tonight?",
      "A little doodle beneath the night sky.",
      "What’s the latest from your imagination?",
      "The lamps are low. What’s catching your interest?",
      "A nighttime hello, with slippers on.",
      "Got a puzzle to ponder in the hush?",
      "A late-evening spark for the sketchbook.",
      "What’s peeking out of your idea drawer?",
      "A little wonder in the pool of lamplight.",
      "Hello, keeper of curious nighttime thoughts.",
      "An unexpected idea on the way to dreamland?",
      "What shall we explore in tonight’s quiet corner?",
    ];
    const index = Math.floor(Math.random() * (phrases.length + generalGreetings.length));
    return index < phrases.length ? phrases[index] : generalGreetings[index - phrases.length];
  });
  const messageAgents = $derived(view ? [] : subagents.all);
  const mainAgent = $derived(messageAgents.find(agent => agent.kind === "main"));
  // While this surface is hidden (Usage, Changes or the overview in front),
  // keep the last shown rows without reading the transcript, so live updates
  // build no rows and re-render nothing. Showing it again builds rows once
  // from the store's current state. A thread switched while hidden shows no
  // stale rows from the previous thread.
  const conversationKey = $derived(`${store.viewKey}/${child ? subagents.selectedId : "root"}`);
  let rows = $state.raw<GroupedConversationRow[]>([]);
  let deriving = $state(false);
  let rowsKey: string | null = null;
  let completedSource: typeof items | null = null;
  let durable = $state.raw<DurableConversation>({ rows: [], tools: new Map(), results: new Map() });
  let durableItems = $state.raw<ConversationItem[]>([]);
  let historyGeneration = 0;
  type HistoryDestination = { kind: "source"; id: string } | { kind: "find"; query: string; step: number };
  let pendingNavigation = $state.raw<(HistoryDestination & { key: string | null; generation: number }) | null>(null);
  function requestHistoryNavigation(destination: HistoryDestination) {
    pendingNavigation = { ...destination, key: conversationKey, generation: historyGeneration };
  }
  // Only names actually referenced by an exchange affect historical labels.
  // Adding/removing an unrelated roster card must not invalidate its history.
  const communicationEndpoints = $derived.by(() => {
    const endpoints = new Set<string>();
    for (const row of durable.rows) if (row.kind === "message" && row.annotation?.kind === "communication" && row.annotation.exchange) {
      endpoints.add(row.annotation.exchange.from); endpoints.add(row.annotation.exchange.to);
    }
    return endpoints;
  });
  const contextKey = $derived(JSON.stringify({
    agentId: child ? childItems[0]?.conversationContext?.agentId : mainAgent?.id,
    agentName: child?.name ?? mainAgent?.agent ?? "Parent",
    agents: messageAgents.filter(agent => communicationEndpoints.has(agent.id) || communicationEndpoints.has(agent.agent)).map(agent => ({ id: agent.id, name: agent.agent })),
    parentId: child ? childItems[0]?.conversationContext?.parentId : null,
    parentName: child ? childItems[0]?.conversationContext?.parentName : null,
  }));
  $effect(() => {
    const key = conversationKey;
    const source = items;
    if (key !== rowsKey) {
      rowsKey = key;
      completedSource = null;
      durable = { rows: [], tools: new Map(), results: new Map(), lastItem: source.at(-1) };
      durableItems = [];
      rows = [];
      untrack(() => { if (pendingNavigation?.key !== key) pendingNavigation = null; });
    }
    if (!visible) return;
    if (source === completedSource) {
      deriving = false;
      return;
    }
    // Never restart these full-history passes for a live-only delta. Keep the
    // last complete same-conversation history until its replacement finishes:
    // unchanged keyed rows, their measurements and browser selections survive.
    // Only a conversation identity change clears the displayed history.
    completedSource = null;
    historyGeneration++;
    untrack(() => {
      if (pendingNavigation?.key === key) pendingNavigation = { ...pendingNavigation, generation: historyGeneration };
    });
    const work = deriveDurableConversation(source);
    const completed = (value: DurableConversation) => {
      durable = value;
      durableItems = source;
      completedSource = source;
      deriving = false;
    };
    if (source.length < 1000) {
      let step = work.next();
      while (!step.done) step = work.next();
      completed(step.value);
      return;
    }
    let cancelled = false;
    let frame = 0;
    let task: ReturnType<typeof setTimeout>;
    // A frame paces the slices, but its pre-paint callback must stay cheap.
    // Run derivation (and its completion's reactive layout) in the next task.
    const afterFrame = () => { if (!cancelled) task = setTimeout(advance, 0); };
    deriving = true;
    const advance = () => {
      if (cancelled) return;
      const until = performance.now() + 4;
      let step = work.next();
      while (!step.done && performance.now() < until) step = work.next();
      if (step.done) completed(step.value);
      else frame = requestAnimationFrame(afterFrame);
    };
    frame = requestAnimationFrame(afterFrame);
    return () => { cancelled = true; cancelAnimationFrame(frame); clearTimeout(task); work.return({ rows: [], tools: new Map(), results: new Map() }); };
  });
  let projectionPending = $state(false);
  let turnPresentation = $state.raw<TurnPresentation>({ folds: new Map(), files: new Map(), terminal: new Set() });
  const turnProjector = new TurnPresentationProjector();
  const unfoldedTurns = new SvelteSet<string>();
  const revealedPrompts = new SvelteMap<string, number>();
  $effect(() => { conversationKey; unfoldedTurns.clear(); revealedPrompts.clear(); });
  const foldSelection = $derived.by(() => {
    const hidden = new Set<string>(), anchors = new Set<string>();
    for (const fold of turnPresentation.folds.values()) if (!unfoldedTurns.has(fold.id)) {
      anchors.add(fold.anchor);
      for (const id of fold.rows) if (id !== fold.anchor) hidden.add(id);
    }
    return { hidden, anchors };
  });
  function visibleTurnRows(list: GroupedConversationRow[]) {
    const { hidden, anchors } = foldSelection;
    return list.filter(row => !hidden.has(row.id)).map(row => anchors.has(row.id) ? { ...row, foldedTurn: true } : row);
  }
  const foldedPrefix = $derived.by(() => {
    const prefix = projected?.plan.prefix ?? [];
    const count = Math.max(0, prefix.length - 1);
    return { count, rows: visibleTurnRows(prefix.slice(0, count)) };
  });
  // Long logs arrive split into bounded rows (#326); after folding, each log is one work-log row (noli#338).
  const foldedRows = $derived(mergeWorkLogs([...foldedPrefix.rows, ...visibleTurnRows(rows.slice(foldedPrefix.count))]));
  // Every row, folded or not, one per log: what find, navigation and the live summary read.
  const timelineRows = $derived(mergeWorkLogs(rows));
  const foldHeaders = $derived(new Map([...turnPresentation.folds.values()].map(fold => [fold.anchor, fold])));
  // When each work-log entry was recorded, for its row's hover time (noli#338); extended per appended tail.
  const timeOf = $derived(entryTimes(durableItems));
  // The active turn's Working-for header, its one live row and the Thinking fallback (spec 3.6).
  const liveWork = $derived(liveActivity(timelineRows, { running: !child && !view && store.openRunning, startedMs: null, compacting: store.live?.session?.activity === "compacting" }));
  const lastRowId = $derived(foldedRows.at(-1)?.id);
  function unfoldFor(id: string) {
    for (const fold of turnPresentation.folds.values()) if (fold.rows.has(id)) unfoldedTurns.add(fold.id);
    const row = rows.find(row => row.id === id);
    if (row?.kind === "message") revealedPrompts.set(row.item.id, (revealedPrompts.get(row.item.id) ?? 0) + 1);
    flushSync();
  }
  let projected = $state.raw<{ key: string; base: DurableConversation; context: string; signature: string; notifications: typeof subagents.notifications; plan: HistoricalProjection } | null>(null);
  // A primitive derived key is a reactive boundary: replacing the roster's
  // progress records neither restarts nor cancels a cooperative history pass.
  const projectionKey = $derived(JSON.stringify(subagentProjection(messageAgents, child ? subagents.selectedId : null)));
  // The adapter retains this array until notification inputs change. Report
  // bytes never enter the recurring roster key or get cloned on progress ticks.
  const projectionNotifications = $derived(view ? [] : subagents.notifications);
  $effect(() => {
    const key = conversationKey;
    if (!visible) return;
    const base = durable;
    const context = contextKey;
    const placement = projectionKey;
    const { agents, parentId } = JSON.parse(placement) as ReturnType<typeof subagentProjection>;
    const notificationSource = projectionNotifications;
    const source = durableItems;
    const childView = !!child;
    // A frozen copy of the positions this cooperative pass reads (prompt
    // positions and pending live output), not of every streamed block.
    const order = untrack(() => !childView && !view && open?.liveOrder ? { ...open.liveOrder, items: { ...open.liveOrder.items }, pending: { ...open.liveOrder.pending } } : undefined);
    const signature = JSON.stringify({ context, placement, childView });
    if (untrack(() => projected?.key === key && projected.base === base && projected.signature === signature && projected.notifications === notificationSource)) {
      projectionPending = false;
      return;
    }
    const notifications = untrack(() => subagentProjection([], parentId, notificationSource).notifications);
    const previous = untrack(() => projected);
    // Historical invalidation tracks only referenced labels, but a live tool
    // can introduce any endpoint. Keep the complete roster in the tail context.
    const fullContext = { ...JSON.parse(context), agents: agents.map(agent => ({ id: agent.id, name: agent.agent })) };
    // This generator never reads live tools/drafts. Streaming cannot cancel
    // historical grouping/card insertion or postpone pending navigation.
    const work = (function* () {
      const plan = previous?.key === key && previous.base === base && previous.context === context && previous.plan.childView === childView
        ? yield* updateHistoricalProjection(previous.plan, agents, parentId, notifications, fullContext)
        : yield* deriveHistoricalProjection(base, source, fullContext, childView, agents, parentId, notifications, order);
      // Only the cards' placement and liveness reach the folds; progress updates change neither and read no rows there.
      const turns = yield* turnProjector.project(applyProjectedLive(plan, [], [], order), source, `${key}/${context}`, subagentCards(agents, parentId, notifications));
      return { plan, turns };
    })();
    const install = ({ plan, turns }: { plan: HistoricalProjection; turns: TurnPresentation }) => {
      projected = { key, base, context, signature, notifications: notificationSource, plan };
      turnPresentation = turns;
      projectionPending = false;
    };
    if (source.length < 1000) {
      let step = work.next();
      while (!step.done) step = work.next();
      install(step.value);
      return;
    }
    const first = work.next();
    if (first.done) { install(first.value); return; }
    let cancelled = false;
    let frame = 0;
    let task: ReturnType<typeof setTimeout>;
    const afterFrame = () => { if (!cancelled) task = setTimeout(advance, 0); };
    projectionPending = true;
    const advance = () => {
      if (cancelled) return;
      const until = performance.now() + 4;
      let step = work.next();
      while (!step.done && performance.now() < until) step = work.next();
      if (step.done) install(step.value);
      else frame = requestAnimationFrame(afterFrame);
    };
    frame = requestAnimationFrame(afterFrame);
    return () => { cancelled = true; cancelAnimationFrame(frame); clearTimeout(task); work.return({ plan: untrack(() => projected?.plan)!, turns: untrack(() => turnPresentation) }); };
  });
  let installedStatic: HistoricalProjection | null = null;
  $effect(() => {
    if (!visible) return;
    const current = projected;
    if (!current || current.key !== conversationKey) return;
    const tools = $state.snapshot(runningTools), liveDrafts = $state.snapshot(drafts);
    // Read synchronously; `liveOrderRevision` signals its in-place changes.
    const order = open?.liveOrderRevision === undefined ? undefined : open.liveOrder;
    if (!tools.length && !liveDrafts.length && installedStatic === current.plan) return;
    rows = applyProjectedLive(current.plan, tools, liveDrafts, order);
    installedStatic = !tools.length && !liveDrafts.length ? current.plan : null;
  });

  let rowsView = $state<ConversationRows | null>(null);
  onMount(() => {
    const reveal = (event: Event) => {
      const reference = (event as CustomEvent<ContextReference>).detail;
      if (child || reference.source.machineId !== open?.machineId || reference.source.threadId !== open?.id || !reference.source.itemId) return;
      requestHistoryNavigation({ kind: "source", id: reference.source.itemId });
    };
    window.addEventListener(CONTEXT_SOURCE_EVENT, reveal);
    return () => window.removeEventListener(CONTEXT_SOURCE_EVENT, reveal);
  });
  // tick() only flushes Svelte, not cooperative history work. Navigation waits
  // for the complete projection and its keyed row layout, then rechecks the
  // destination's selection/generation before touching scroll state.
  $effect(() => {
    const destination = pendingNavigation;
    const target = rowsView;
    if (!destination || !target || !visible || deriving || projectionPending || completedSource !== items || destination.key !== conversationKey || destination.generation !== historyGeneration) return;
    // Read the merged rows only when navigation is pending.
    const installed = timelineRows;
    void tick().then(() => {
      if (pendingNavigation !== destination || destination.key !== conversationKey || destination.generation !== historyGeneration || deriving || projectionPending || !visible || rowsView !== target || timelineRows !== installed) return;
      pendingNavigation = null;
      if (destination.kind === "source") {
        const id = destination.id;
        const sourceRow = installed.find(row => row.kind === "message" ? row.item.id === id : row.kind === "exchange" ? row.messages.some(message => message.item.id === id) : row.kind === "worklog" ? row.parts.some(part => part.some(entry => entry.id === id)) : false);
        if (sourceRow) { atBottom = false; unfoldFor(sourceRow.id); target.reveal(sourceRow.id); }
      } else if (findOpen && findQuery === destination.query && matches.length) {
        findIndex = (Math.min(findIndex, matches.length - 1) + destination.step + matches.length) % matches.length;
        revealMatch(matches[findIndex]!);
      }
    });
  });

  // Following the bottom is applied by the rows, once per frame, from the
  // current layout. A hidden surface never scrolls (or forces layout): a
  // thread selected while hidden or a child poll completing while hidden
  // only records that the reader follows the bottom; showing applies it.
  export function scrollToBottom() {
    atBottom = true;
  }

  /** Keeps the row the reader is looking at in place while earlier rows are added above it. */
  export function holdPosition() {
    rowsView?.hold();
    atBottom = false;
  }

  async function loadEarlier() {
    if (loadingHistory) return;
    loadingHistory = true;
    holdPosition();
    try {
      await store.loadOlder();
    } finally {
      loadingHistory = false;
    }
  }

  // Turns before the loaded history come from the snapshot's marks: the rail
  // spans the whole conversation, and choosing one pages history in to it.
  const turnMarks = $derived(child || view ? [] : (open?.snapshot.turns ?? []));
  const loadedTurns = $derived(navigation.turns);
  const earlierTurns = $derived(unloadedTurns(turnMarks, loadedTurns));
  const allTurns = $derived(earlierTurns.length ? [...earlierTurns, ...loadedTurns] : loadedTurns);
  // The turn being paged in shows as current at once (optimistic).
  let turnRequest = $state.raw<{ key: string; id: string } | null>(null);
  const turnNavigation = $derived.by((): TurnNavigation => {
    const requested = turnRequest?.key === conversationKey ? allTurns.findIndex((turn) => turn.id === turnRequest!.id) : -1;
    const current = requested >= 0 ? requested : loadedTurns.length ? earlierTurns.length + navigation.current : earlierTurns.length - 1;
    return { turns: allTurns, current };
  });
  let turnPaging = false;
  function selectTurn(index: number) {
    if (index >= earlierTurns.length) {
      turnRequest = null;
      rowsView?.jumpTurn(index - earlierTurns.length);
      return;
    }
    turnRequest = { key: conversationKey, id: allTurns[index]!.id };
    void pageInTurn();
  }
  /** Loads earlier pages until the requested turn's prompt is loaded; one loop at a time follows the latest request. */
  async function pageInTurn() {
    if (turnPaging) return;
    turnPaging = true;
    try {
      while (turnRequest && turnRequest.key === conversationKey && olderBefore && !items.some((item) => item.id === turnRequest!.id)) {
        const before = olderBefore;
        await loadEarlier();
        if (olderBefore === before) break;
      }
      // Nothing further to load (failed, offline or another load in progress): drop the request.
      if (turnRequest && !items.some((item) => item.id === turnRequest!.id)) turnRequest = null;
    } finally {
      turnPaging = false;
    }
  }
  // Jump once the paged-in prompt is a laid-out turn.
  $effect(() => {
    const request = turnRequest;
    const at = request?.key === conversationKey ? loadedTurns.findIndex((turn) => turn.id === request.id) : -1;
    if (at < 0) return;
    untrack(() => {
      turnRequest = null;
      rowsView?.jumpTurn(at);
    });
  });

  // A newly opened thread or conversation always starts at the bottom.
  $effect(() => {
    store.viewKey;
    atBottom = true;
  });

  // Conversation find searches every loaded row, mounted or not (see
  // `rowText`), reveals the current match and highlights matches in mounted
  // rows. It opens with ⌘F / Ctrl+F while this conversation is shown.
  let findOpen = $state(false);
  let findQuery = $state("");
  let findIndex = $state(0);
  let findInput = $state<HTMLInputElement | null>(null);
  const matches = $derived(findOpen ? findMatches(timelineRows, findQuery) : []);
  const matchCount = $derived(matches.reduce((sum, match) => sum + match.count, 0));
  const currentMatch = $derived(matches[Math.min(findIndex, matches.length - 1)]?.id ?? null);
  const highlights = typeof CSS !== "undefined" && "highlights" in CSS;

  /**
   * Brings a match into view, with its first occurrence visible even in a tall message. A hit
   * inside a work log opens the turn's fold and the entry's group, mounts its part and scrolls
   * the group's list to the entry.
   */
  function revealMatch(match: FindMatch) {
    atBottom = false;
    unfoldFor(match.id);
    // One request at a time: this hit replaces any earlier one.
    revealing = match.entry ? match : null;
    rowsView?.revealEntry(match.entry ?? null);
    const needle = findQuery.trim().toLowerCase();
    const target = (row: HTMLElement) => {
      const entry = match.entry ? row.querySelector<HTMLElement>(`[data-activity-id="${CSS.escape(match.entry)}"]`) : null;
      if (entry) {
        const list = entry.closest<HTMLElement>(".work-list");
        if (list) list.scrollTop += entry.getBoundingClientRect().top - list.getBoundingClientRect().top - list.clientHeight / 3;
        return entry.getBoundingClientRect().top - row.getBoundingClientRect().top;
      }
      const walker = document.createTreeWalker(row, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode as Text;
        const at = node.data.toLowerCase().indexOf(needle);
        if (at < 0) continue;
        const range = new Range();
        range.setStart(node, at);
        range.setEnd(node, at + needle.length);
        return range.getBoundingClientRect().top - row.getBoundingClientRect().top;
      }
      return null;
    };
    rowsView?.reveal(match.id, target);
    if (!match.entry) return;
    // The group opens and its part mounts as the row renders; place the entry again once it has,
    // then consume the request, so a group the reader collapses later stays collapsed (one-shot).
    requestAnimationFrame(() => {
      if (revealing !== match) return;
      rowsView?.reveal(match.id, target);
      endReveal();
    });
  }
  // The find hit whose entry is being revealed; another hit, a changed query or closing find ends it.
  let revealing: FindMatch | null = null;
  function endReveal() {
    revealing = null;
    rowsView?.revealEntry(null);
  }
  function showMatch(step: number) {
    requestHistoryNavigation({ kind: "find", query: findQuery, step });
  }
  function closeFind() {
    findOpen = false;
    findQuery = "";
    endReveal();
    untrack(() => { if (pendingNavigation?.kind === "find") pendingNavigation = null; });
    if (highlights) { CSS.highlights.delete("conversation-find"); CSS.highlights.delete("conversation-find-current"); }
  }
  // A new query starts at its first match; live updates to `rows` do not move the reader.
  $effect(() => {
    findQuery;
    untrack(() => {
      endReveal();
      findIndex = 0;
      if (findOpen && findQuery.trim()) requestHistoryNavigation({ kind: "find", query: findQuery, step: 0 });
    });
  });
  $effect(() => { if (!visible && findOpen) closeFind(); });
  $effect(() => { store.viewKey; closeFind(); });

  /** Highlights matches in mounted rows; runs after the window changes. */
  function highlight() {
    if (!highlights) return;
    const needle = findOpen ? findQuery.trim().toLowerCase() : "";
    const all: Range[] = [];
    const current: Range[] = [];
    const root = scroller?.querySelector(".timeline");
    if (needle && root) {
      const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
      while (walker.nextNode()) {
        const node = walker.currentNode as Text;
        const text = node.data.toLowerCase();
        const rowId = node.parentElement?.closest<HTMLElement>("[data-row-id]")?.dataset.rowId;
        for (let at = text.indexOf(needle); at !== -1; at = text.indexOf(needle, at + needle.length)) {
          const range = new Range();
          range.setStart(node, at);
          range.setEnd(node, at + needle.length);
          (rowId === currentMatch ? current : all).push(range);
        }
      }
    }
    CSS.highlights.set("conversation-find", new Highlight(...all));
    CSS.highlights.set("conversation-find-current", new Highlight(...current));
  }
  $effect(() => { findQuery; currentMatch; findOpen; highlight(); });

  function onwindowkeydown(event: KeyboardEvent) {
    if (!visible || !open || event.defaultPrevented || event.isComposing || event.altKey || event.shiftKey || !(event.metaKey || event.ctrlKey) || event.key.toLowerCase() !== "f") return;
    if (document.querySelector("dialog[open]") || (event.target instanceof Element && event.target.closest(".xterm"))) return;
    event.preventDefault();
    findOpen = true;
    void tick().then(() => { findInput?.focus(); findInput?.select(); });
  }
  function onfindkeydown(event: KeyboardEvent) {
    if (event.key === "Enter") { event.preventDefault(); showMatch(event.shiftKey ? -1 : 1); }
    else if (event.key === "Escape") { event.preventDefault(); event.stopPropagation(); closeFind(); }
  }

  // The store asks for focus after it opens a thread the user just created.
  // Wait a frame: a closing modal dialog restores focus to its opener first.
  // A request is used once: the composer remounts on every thread selection
  // (none is shown while a selection loads), which must not take focus.
  let focusedTick = 0;
  $effect(() => {
    if (child) return;
    const request = store.composerFocusTick;
    const target = composer;
    if (request === focusedTick || !target) return;
    const frame = requestAnimationFrame(() => { focusedTick = request; target.focus(); });
    return () => cancelAnimationFrame(frame);
  });

  export function sendFromShortcut(event?: KeyboardEvent) {
    composer?.sendFromShortcut(event);
  }
</script>

<svelte:window onkeydown={onwindowkeydown} />

{#snippet workingHeader(startedMs: number | null, compacting: boolean)}
  <!-- T3's working row (TimelineWorkGroupRows.tsx WorkingTimelineRow) after the active prompt, with Noli's braille progress; one shared clock ticks every timer. -->
  {@const seconds = startedMs === null ? 0 : Math.max(0, Math.floor((secondClock.now - startedMs) / 1000))}
  <div class="working-row">
    <OmpProgress active />
    {#if compacting}<span class="shimmer" use:liveMotion={() => visible}>Compacting…</span>
    {:else if startedMs !== null}<span>Working for {seconds < 60 ? `${seconds}s` : formatDuration(seconds * 1000)}</span>
    {:else}<span>Working…</span>{/if}
  </div>
{/snippet}

{#snippet thinkingRow(thought: string | null)}
  <!-- T3's Thinking row: the final live row when nothing else is (spec 3.6). -->
  {#snippet brain()}<ThinkingEffort level={store.live?.session?.thinking ?? "unavailable"} compact />{/snippet}
  <div class="thinking-row" data-work-kind="thinking">
    {#if thought}<div class="activity-head thought-line"><span class="activity-icon">{@render brain()}</span><span class="activity-label"><span class="thought">{thought}</span></span></div>{/if}
    <WorkLogRow icon={brain} label="Thinking" live />
  </div>
{/snippet}

<section class="thread" class:wide={chatWidth === "wide"} class:full={chatWidth === "full"} aria-label={child ? `${child.name} conversation` : "Thread"}>
  {@render childHeader?.()}
  {#if store.opening && !store.pendingChat}
    {@const opening = store.opening}
    {@const offline = !store.isConnected(opening.machineId)}
    {@const summary = store.openingSummary}
    {#if offline}
      <StateMessage title={`Waiting for ${store.machineLabel(opening.machineId)}`} detail={`${summary?.title || "This thread"} opens when the machine reconnects.`} />
    {:else if opening.error}
      <StateMessage failed title={`Couldn’t open ${summary?.title || "this thread"}`} detail={opening.error}>
        {#snippet actions()}<button class="btn sm" type="button" onclick={() => store.retryOpening()}>Try again</button>{/snippet}
      </StateMessage>
    {:else}
      <div class="opening-timeline conversation-column loading-delay" aria-busy="true">
        <span class="visually-hidden" role="status">Opening {summary?.title || "thread"}</span>
        <div class="opening-user"><Skeleton width="72%" height="14px" /><Skeleton width="48%" height="14px" /></div>
        <div class="opening-assistant"><Skeleton width="82%" height="12px" /><Skeleton width="94%" height="12px" /><Skeleton width="65%" height="12px" /></div>
        <div class="opening-tool"><Skeleton width="38%" height="12px" /><Skeleton width="72%" height="10px" /></div>
        <div class="opening-assistant"><Skeleton width="88%" height="12px" /><Skeleton width="60%" height="12px" /></div>
        {#if summary?.preview && summary.last_activity_ms}<p class="opening-preview">Last reply {relativeTime(summary.last_activity_ms)}. {summary.preview}</p>{/if}
      </div>
    {/if}
  {:else if !open && !store.pendingChat}
    <div class="empty">
      {#if !store.inboxesReady}
        <h3>Getting the rest of your threads</h3>
        <p>Other devices are still loading or offline. Pick an available thread or start a new chat.</p>
      {:else}
      {#if store.projects.length === 0}
        <NoliLogo variant="wordmark" size={64} title={null} working={store.anyAgentRunning} themeKey={`${appearance.theme.id}/${appearance.variant.label}`} />
        <h3>Welcome to Noli</h3>
        <p>Start a chat, or add a folder or repository as a project.</p>
      {:else}
        <NoliLogo variant="wordmark" size={48} working={store.anyAgentRunning} themeKey={`${appearance.theme.id}/${appearance.variant.label}`} />
        <h3>No thread open</h3>
        <p>Pick a thread from the inbox, or press <span class="kbd">⌘T / Ctrl+T</span> to start one.</p>
      {/if}
      {/if}
    </div>
  {:else}
    {#if view}
      <div class="superseded-bar">
        <span>An earlier conversation, replaced by a branch. Read-only.</span>
        <button class="btn sm" type="button" onclick={() => store.viewBinding(null)}>Back to current</button>
      </div>
    {/if}
    {#if findOpen}
      <div class="find-bar" role="search" aria-label="Find in conversation">
        <Icon name="search" size={14} />
        <input bind:this={findInput} bind:value={findQuery} type="search" placeholder="Find in conversation" aria-label="Find in conversation" autocomplete="off" onkeydown={onfindkeydown} />
        <span class="find-count" role="status">{findQuery.trim() ? (matches.length ? `${Math.min(findIndex, matches.length - 1) + 1} of ${matches.length} messages · ${matchCount} matches` : "No matches") : ""}</span>
        <button class="btn ghost sm icon" type="button" aria-label="Previous match" data-tooltip="Previous match (Shift+Enter)" disabled={!matches.length} onclick={() => showMatch(-1)}><span class="flip"><Icon name="chevron" size={12} /></span></button>
        <button class="btn ghost sm icon" type="button" aria-label="Next match" data-tooltip="Next match (Enter)" disabled={!matches.length} onclick={() => showMatch(1)}><Icon name="chevron" size={12} /></button>
        <button class="btn ghost sm icon" type="button" aria-label="Close find" data-tooltip="Close (Escape)" onclick={closeFind}><Icon name="x" size={14} /></button>
      </div>
    {/if}
    <div class="transcript" class:welcome-hidden={welcoming}>
    <div class="scroll" bind:this={scroller} aria-busy={deriving || projectionPending}>
      <div class="timeline">
        {#if childStatus || ((deriving || projectionPending) && !rows.length) || (!child && olderBefore) || (!welcoming && items.length === 0 && drafts.length === 0)}
        <div class="timeline-meta conversation-column">
        {@render childStatus?.()}
        {#if (deriving || projectionPending) && !rows.length}<p role="status" aria-live="polite">Loading conversation history…</p>{/if}
        {#if !child && olderBefore}
          <!-- T3's load-earlier control: a centred text button between hairlines. -->
          <div class="load-earlier">
            <span class="load-earlier-line"></span>
            <button class="older" type="button" disabled={olderLoading || loadingHistory} onclick={loadEarlier}>
              {#if olderLoading || loadingHistory}<span class="spinner sm"></span>{/if}{olderLoading || loadingHistory ? "Loading earlier messages…" : "Load earlier messages"}
            </button>
            <span class="load-earlier-line"></span>
          </div>
        {/if}
        {#if !welcoming && !store.pendingChat?.setup && items.length === 0 && drafts.length === 0}
          <div class="empty tall">
            <h3>No messages in this conversation</h3>
          </div>
        {/if}
        </div>
        {/if}
        {#key conversationKey}
          <ConversationRows bind:this={rowsView} rows={foldedRows} {scroller} {visible} bind:following={atBottom} pinned={currentMatch} onrender={highlight} onfollow={onChildScroll} onnavigation={(next) => navigation = next}>
            {#snippet row(row: TimelineRow)}
              {@const fold = foldHeaders.get(row.id)}
              {#if fold}
                {@const unfolded = unfoldedTurns.has(fold.id)}
                {@const toggle = () => { if (unfolded) unfoldedTurns.delete(fold.id); else unfoldedTurns.add(fold.id); }}
                {#if fold.kind === "superseded"}
                  <!-- T3's attempt fold (MessagesTimeline.tsx AttemptFoldTimelineRow): a quiet bordered button. -->
                  <button class="turn-fold attempt" type="button" aria-expanded={unfolded} onclick={toggle}>
                    <span class="fold-chevron" aria-hidden="true"><Icon name="chevron" size={14} /></span>
                    <span class="fold-label">{foldLabel(fold)}</span>
                    {#if foldCause(fold)}<span class="turn-fold-cause">{foldCause(fold)}</span>{/if}
                  </button>
                {:else}
                  <!-- T3's turn fold (TurnFoldTimelineRow): the label and a chevron over a rule, the start time on hover. -->
                  <div class="fold-row">
                    <button class="turn-fold" type="button" aria-expanded={unfolded} onclick={toggle}>
                      <span class="fold-label">{foldLabel(fold)}</span>
                      <span class="fold-chevron" aria-hidden="true"><Icon name="chevron" size={14} /></span>
                    </button>
                    <time class="fold-time" datetime={new Date(fold.startedMs).toISOString()}>{clockTime(fold.startedMs)}</time>
                  </div>
                {/if}
              {/if}
              {#if !fold || unfoldedTurns.has(fold.id)}
              {#if row.kind === "subagents"}
                {#if row.agents.length > 1 || (!row.notification && messageAgents.some(agent => row.agents.some(parent => parent.id === agent.parent_id)))}
                  <SubagentGroupCard agents={row.agents} all={messageAgents} />
                {:else}
                  <SubagentCard agent={row.agents[0]!} all={messageAgents} notification={row.notification} />
                {/if}
              {:else if row.kind === "worklog"}
                <ActivityDrawer {row} {timeOf} live={liveWork.liveRowId === row.id ? liveWork : null} machineId={open?.machineId} threadId={open?.id} agentId={child ? childItems[0]?.conversationContext?.agentId : undefined} />
              {:else if row.kind === "exchange"}
                <AgentMessageThread exchange={row} machineId={open?.machineId} threadId={open?.id} agentId={child ? childItems[0]?.conversationContext?.agentId : undefined} />
              {:else if row.kind === "draft"}
                <StreamDraftView draft={row.draft} />
              {:else}
                <TimelineItemView
                  item={row.item}
                  machineId={open?.machineId}
                  threadId={open?.id}
                  agentId={child ? childItems[0]?.conversationContext?.agentId : undefined}
                  annotation={row.annotation}
                  changedFiles={turnPresentation.files.get(row.id)}
                  copyAnswer={turnPresentation.terminal.has(row.id) ? () => answerText(items.find(entry => entry.id === row.item.id) ?? row.item) : null}
                  revealPrompt={revealedPrompts.get(row.item.id) ?? 0}
                  onRevealPrompt={() => revealedPrompts.delete(row.item.id)}
                  {runningTools}
                  onOpenBranch={canBranch && !view && row.item.entry_id && (row.item.body.kind === "prompt" || row.item.body.kind === "user_message")
                    ? () => openBranch(row.item)
                    : null}
                />
              {/if}
              {/if}
              {#if liveWork.header && row.id === liveWork.header.afterRowId}{@render workingHeader(liveWork.header.startedMs, liveWork.fallback === "compacting")}{/if}
              {#if liveWork.fallback === "thinking" && !liveWork.liveRowId && row.id === lastRowId}{@render thinkingRow(liveWork.thought)}{/if}
            {/snippet}
          </ConversationRows>
        {/key}
        {#if store.pendingChat?.setup}
          {@const setup = store.pendingChat.setup}
          <div class="setup-timeline conversation-column">
            {#if setup.error && !items.some(item => item.turn_id === setup.sendId)}<div class="setup-prompt">{setup.text || "Image attachment"}</div>{/if}
            <ol class="setup-steps" aria-label="Thread setup" aria-busy={store.pendingChat.sending}>
              {#each setup.steps as step (step.phase)}
                {@const failed = !!setup.error && step.phase === setup.phase}
                {@const live = !setup.error && step.phase === setup.phase}
                {@const done = step.endedMs !== null && !failed && !live}
                <li class:failed class:live>
                  <span class="setup-glyph" class:done aria-hidden="true">{#if failed}<Icon name="x" size={14} />{:else if live}<span class="spinner sm"></span>{:else if done}<Icon name="check" size={14} />{:else}○{/if}</span>
                  <div><span>{step.title}</span>{#if failed}<p role="alert">{setup.error}</p>{:else if live}<span class="visually-hidden" role="status">In progress</span>{/if}{#if step.phase === "opening" && store.openSummary?.workspace.path}<p class="setup-detail">{store.openSummary.workspace.path}</p>{/if}</div>
                  {#if done && step.startedMs !== null && step.endedMs !== null}<span class="setup-duration">{((step.endedMs - step.startedMs) / 1000).toFixed(1)} s</span>{/if}
                </li>
              {/each}
            </ol>
          </div>
        {/if}
      </div>
    </div>
      <TimelineNavigation navigation={turnNavigation} {visible} onselect={selectTurn} />
      <div class="transcript-gutter">
        {#if child ? childJump : !atBottom}
          <button class="btn jump" type="button" aria-label="Scroll to bottom" data-tooltip="Scroll to bottom" onclick={() => child ? onChildJump?.() : scrollToBottom()}>
            <svg viewBox="0 0 24 24" width="18" height="18" aria-hidden="true"><path d="M12 5v14m-6-6 6 6 6-6" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" /></svg>
          </button>
        {/if}
      </div>
    </div>
    {#if attachment}
      <section id="attachment-download" class="action-dock" bind:this={attachmentPanel} tabindex="-1" aria-label="Attachment download">
        <header><strong>Attachment download</strong><button class="btn ghost sm" type="button" onclick={closeAttachment}>Close</button></header>
        {#key `${attachment.machineId}:${attachment.threadId}:${attachment.body.attachment_id}`}
          <AttachmentDownload body={attachment.body} machineId={attachment.machineId} threadId={attachment.threadId} bind:downloading={attachmentDownloading} />
        {/key}
        {#if attachmentDownloading && attachmentNotice}<p role="status">{attachmentNotice}</p>{/if}
      </section>
    {/if}
    {#if branchPoint && canBranch && !view}
      <section id="branch-thread" class="action-dock" aria-label="Branch thread">
        <strong>Branch thread from this message?</strong>
        <p class="branch-preview">{branchPoint.body.kind === "prompt" || branchPoint.body.kind === "user_message" ? branchPoint.body.text : ""}</p>
        <p>Later messages stay in the previous conversation.</p>
        <div class="dock-actions"><button bind:this={branchAction} class="btn sm" type="button" onclick={branchHere}>Branch thread</button><button class="btn ghost sm" type="button" onclick={() => branchPoint = null}>Cancel</button></div>
      </section>
    {/if}
    {#if child}
      <div class="composer-slot"><Composer bind:this={composer} {child} {sessionDock} onSend={() => { scrollToBottom(); onChildJump?.(); }} /></div>
    {:else if store.openReadOnly}
      <div class="archived-bar">
        <span>This thread is archived. Its history is read-only.</span>
        <button class="btn sm" type="button" onclick={() => open && store.unarchiveThread(open.machineId, open.id)}>Restore to inbox</button>
      </div>
      <div class="readonly-dock conversation-column">{@render sessionDock?.()}</div>
    {:else if !view}
      <div class="composer-slot" class:welcoming>
        {#if welcoming}
          <div class="greeting">
            <h1>{greeting}</h1>
            {#if store.pendingChat && !store.pendingChat.sending && !store.pendingChat.threadId}
              <div class="draft-project">
                <button type="button" class="project-picker" onclick={() => window.dispatchEvent(new Event("noli:choose-project"))}>{store.pendingChat.projectId ? store.project(store.pendingChat.machineId, store.pendingChat.projectId)?.name ?? "Choose a project" : "No project"}</button>
                {#if store.pendingChat.projectId}<span>or <button type="button" onclick={() => { const chat = store.pendingChat; if (chat) void store.chooseChatProject(store.defaultChatHost(null)?.machineId ?? chat.machineId, null); }}>start without a project</button></span>{/if}
              </div>
            {/if}
          </div>
        {/if}
        {#if store.pendingChat?.setup}
          {@const chat = store.pendingChat}
          {@const setup = chat.setup}
          <div class="setup-strip conversation-column" class:failed={!!setup?.error}>
            <span>{setup?.error ?? (setup?.phase === "opening" ? "Opening thread" : setup?.phase === "sending" ? "Sending prompt" : chat.worktree ? `Creating a worktree from ${chat.base?.replace(/^refs\/(?:heads\/|remotes\/)/, "") ?? store.project(chat.machineId, chat.projectId ?? "")?.default_branch ?? "default branch"}` : chat.projectId ? "Using the current checkout" : "Starting a temporary workspace")}</span>
            {#if setup?.error}<button class="btn sm" type="button" onclick={() => store.retryChatSetup()}>Try again</button>
            {:else}<button class="btn sm" type="button" onclick={() => store.cancelChatSetup()}>Cancel setup</button>{/if}
          </div>
        {/if}
        <Composer bind:this={composer} {sessionDock} onSend={scrollToBottom} />
        {#if store.pendingChat && !store.pendingChat.setup}<NewThreadWorkspace />{/if}
      </div>
    {/if}
  {/if}
</section>

<style>
  .opening-timeline { flex: 1; padding-top: 36px; overflow: hidden; }
  .opening-user { display: flex; flex-direction: column; align-items: flex-end; gap: 12px; width: 60%; margin-left: auto; padding: 18px; border-radius: 14px; background: var(--panel-raised); }
  .opening-assistant { display: flex; flex-direction: column; gap: 14px; margin-top: 32px; }
  .opening-tool { display: flex; flex-direction: column; gap: 14px; width: 76%; margin-top: 28px; padding: 18px; border: 1px solid var(--border); border-radius: 8px; }
  .opening-preview { margin: 30px 0 0; color: var(--muted); font-size: var(--fs-sm); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .setup-timeline { padding-block: 16px 24px; }
  .setup-prompt { width: fit-content; max-width: 80%; margin: 0 0 24px auto; padding: 12px 16px; border-radius: 14px; background: var(--panel-raised); white-space: pre-wrap; }
  .setup-steps { list-style: none; margin: 0; padding: 0 0 0 16px; border-left: 2px solid var(--accent-strong); max-width: 620px; }
  .setup-steps li { display: flex; align-items: baseline; gap: 12px; padding: 10px 0; color: var(--muted); font-size: var(--fs-sm); }
  .setup-steps li > div { flex: 1; min-width: 0; }
  .setup-steps li.live { color: var(--accent-strong); }
  .setup-steps li.failed, .setup-strip.failed { color: var(--bad); }
  .setup-steps p { margin: 4px 0 0; font-size: var(--fs-xs); overflow-wrap: anywhere; }
  .setup-detail { color: var(--muted); font-family: var(--mono); }
  .setup-glyph { display: inline-flex; align-items: center; justify-content: center; width: 16px; flex-shrink: 0; color: var(--faint); }
  .setup-glyph.done { color: var(--ok); }
  .live .setup-glyph { color: var(--accent-strong); }
  .failed .setup-glyph { color: var(--bad); }
  .setup-duration { font-variant-numeric: tabular-nums; font-size: var(--fs-xs); color: var(--muted); }
  .setup-strip { display: flex; align-items: center; justify-content: space-between; gap: 12px; padding-block: 8px; color: var(--text-2); font-size: var(--fs-sm); }
  .setup-strip > span { min-width: 0; overflow-wrap: anywhere; }
  .setup-strip button { flex-shrink: 0; }
  .action-dock { flex-shrink: 0; width: min(calc(var(--chat-max-width, 860px) - 48px), calc(100% - 48px)); margin: 8px auto; padding: 12px 14px; border: 1px solid var(--border); border-radius: 10px; background: var(--panel); font-size: var(--fs-sm); max-height: 35%; overflow: auto; }
  .action-dock header, .dock-actions { display: flex; align-items: center; justify-content: space-between; gap: 10px; }
  .action-dock p { margin: 8px 0; color: var(--muted); }
  .action-dock .branch-preview { color: var(--text); white-space: pre-wrap; overflow: hidden; display: -webkit-box; line-clamp: 3; -webkit-line-clamp: 3; -webkit-box-orient: vertical; }
  .action-dock:focus-visible { outline: 2px solid var(--accent); }
  @media (max-width: 600px) { .action-dock { width: calc(100% - 28px); } }
  .draft-project { display: flex; justify-content: center; align-items: baseline; flex-wrap: wrap; gap: 8px; margin-top: 12px; color: var(--muted); font-size: var(--fs-sm); }
  .draft-project button { padding: 0; border: 0; background: transparent; color: inherit; cursor: pointer; font: inherit; }
  .draft-project .project-picker { border-bottom: 1px dotted var(--muted); color: var(--text-2); }
  .draft-project button:focus-visible { outline: 2px solid var(--accent); outline-offset: 3px; }
  .thread {
    position: relative;
    container-type: inline-size;
    --timeline-gutter: 48px;
    display: flex;
    flex-direction: column;
    flex: 1;
    min-width: 0;
    height: 100%;
    background: var(--bg);
  }
  .thread.wide { --chat-max-width: 1152px; }
  .thread.full { --chat-max-width: 100cqw; }
  /* Use the thread pane, not the scroll viewport: native scrollbar widths must
     not shift the timeline relative to the input dock. The gutter holds both. */
  .thread :global(.conversation-column) {
    width: min(var(--chat-max-width, 920px), calc(100cqw - var(--timeline-gutter)));
    margin-inline-start: max(0px, calc((100cqw - var(--timeline-gutter) - var(--chat-max-width, 920px)) / 2));
    padding-inline: clamp(16px, 4vw, 40px);
  }
  /* In narrow panes the jump button floats over the timeline instead of
     taking reading/input width. Keep its overlay hit area below at 48px. */
  @container (max-width: 600px) {
    .thread :global(.conversation-column) { --timeline-gutter: 0px; }
  }
  .transcript {
    position: relative;
    display: flex;
    flex: 1;
    min-height: 0;
  }
  .transcript.welcome-hidden { display: none; }
  .transcript-gutter {
    position: absolute;
    inset: 0 0 0 auto;
    width: var(--timeline-gutter);
    pointer-events: none;
  }
  .scroll {
    flex: 1;
    min-width: 0;
    overflow-y: auto;
    overscroll-behavior: contain;
    /* The windowed rows keep their own scroll anchor; the browser's would double-correct. */
    overflow-anchor: none;
  }
  .transcript-gutter button { pointer-events: auto; }
  .composer-slot { flex-shrink: 0; min-width: 0; }
  .readonly-dock { padding-block: 4px 20px; }
  .composer-slot.welcoming {
    --timeline-gutter: 0px;
    display: flex;
    flex-direction: column;
    justify-content: safe center;
    flex: 1;
    min-height: 0;
    overflow-y: auto;
    padding: 28px 0;
  }
  .greeting {
    flex-shrink: 0;
    text-align: center;
    padding: 0 28px 24px;
  }
  .greeting h1 {
    margin: 0;
    color: var(--text);
    font-size: clamp(24px, 3vw, 34px);
    font-weight: 500;
    line-height: 1.25;
    letter-spacing: -0.035em;
    text-wrap: balance;
  }
  .timeline {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }
  .timeline-meta {
    display: flex;
    flex-direction: column;
    gap: 20px;
    padding-top: 32px;
  }
  .empty.tall {
    min-height: 240px;
  }
  .load-earlier {
    display: flex;
    align-items: center;
    gap: 12px;
    width: 100%;
  }
  .load-earlier-line {
    flex: 1;
    height: 1px;
    background: color-mix(in srgb, var(--border) 70%, transparent);
  }
  .older {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 2px;
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--muted);
    font: inherit;
    font-size: var(--fs-sm);
    cursor: pointer;
  }
  .older:hover:not(:disabled) {
    color: var(--text);
  }
  .older:disabled {
    cursor: default;
  }
  .older:focus-visible {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }
  .jump {
    position: absolute;
    right: 8px;
    bottom: 12px;
    width: 32px;
    height: 32px;
    padding: 0;
    justify-content: center;
    color: var(--accent);
    border-color: color-mix(in srgb, var(--accent) 50%, var(--border));
    background: color-mix(in srgb, var(--accent) 12%, var(--panel-raised));
    border-radius: 50%;
    box-shadow: var(--shadow);
  }
  .jump:hover:not(:disabled) {
    background: color-mix(in srgb, var(--accent) 22%, var(--panel-raised));
    border-color: var(--accent);
  }
  .jump svg { display: block; flex-shrink: 0; }
  .archived-bar,
  .superseded-bar {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 12px;
    padding: 14px 16px;
    border-top: 1px solid var(--border);
    background: var(--panel);
    color: var(--muted);
    font-size: var(--fs-sm);
  }
  .find-bar {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 6px 12px;
    border-bottom: 1px solid var(--border);
    background: var(--panel);
    color: var(--muted);
  }
  .find-bar input { flex: 1; min-width: 0; height: 28px; border: 0; outline: none; background: transparent; color: var(--text); font-size: var(--fs-sm); }
  .find-count { flex-shrink: 0; font-size: var(--fs-xs); white-space: nowrap; }
  .flip { display: inline-flex; transform: rotate(180deg); }
  :global(::highlight(conversation-find)) { background: color-mix(in srgb, var(--accent) 30%, transparent); color: inherit; }
  :global(::highlight(conversation-find-current)) { background: var(--accent); color: var(--bg); }
  /* T3 fold rows (noli#338 spec 3.1): full width over a 60 % rule, a 14 px muted label in
     tabular numbers, a 14 px chevron turning 90° in 200 ms, the start time on hover. */
  .fold-row { display: flex; align-items: center; gap: 4px; width: 100%; padding: 4px 2px 8px; border-bottom: 1px solid color-mix(in srgb, var(--border) 60%, transparent); }
  .turn-fold { display: inline-flex; align-items: center; gap: 4px; padding: 0 4px; border: 0; border-radius: 6px; background: none; color: var(--muted); font: 14px/1.6 var(--font); font-variant-numeric: tabular-nums; cursor: pointer; transition: color 150ms ease; }
  .turn-fold:hover { color: var(--text); }
  .turn-fold:focus-visible { outline: 2px solid var(--accent); outline-offset: -2px; }
  .fold-chevron { display: inline-flex; transform: rotate(-90deg); transition: transform 200ms ease; }
  .turn-fold[aria-expanded="true"] .fold-chevron { transform: none; }
  .fold-time { margin-left: auto; color: var(--muted); font-size: var(--fs-sm); font-variant-numeric: tabular-nums; white-space: nowrap; opacity: 0; transition: opacity 200ms ease; }
  .fold-row:hover .fold-time, .fold-row:focus-within .fold-time { opacity: 1; }
  .turn-fold.attempt { display: flex; width: 100%; gap: 8px; padding: 8px 10px; border: 1px solid color-mix(in srgb, var(--border) 60%, transparent); background: color-mix(in srgb, var(--panel-hover) 40%, transparent); text-align: left; }
  .turn-fold.attempt:hover { background: var(--panel-hover); }
  .turn-fold.attempt .fold-label { color: var(--text-2); font-size: var(--fs-sm); font-weight: 500; }
  .turn-fold-cause { color: var(--muted); font-size: var(--fs-xs); }
  /* T3's working row: muted 14 px tabular numbers over the same 60 % rule as a fold. */
  .working-row { display: flex; align-items: center; gap: 8px; min-height: 24px; margin-top: 16px; padding: 4px 4px 8px; border-bottom: 1px solid color-mix(in srgb, var(--border) 60%, transparent); color: var(--muted); font: 14px/1.6 var(--font); font-variant-numeric: tabular-nums; }
  .thinking-row { margin-top: 8px; min-width: 0; }
  @media (prefers-reduced-motion: reduce) { .fold-chevron, .fold-time { transition: none; } }
</style>
