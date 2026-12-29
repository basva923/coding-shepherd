# Using Coding Shepherd

The parts that are worth knowing after the
[quick start](../README.md#quick-start). [FEATURES.md](FEATURES.md) lists
everything.

## The message box

Enter sends, Shift+Enter starts a new line (Settings can swap that). While
the agent works, a message steers the running turn; **Queue** saves it for
afterwards (Alt+Enter). Type `/` for commands: the app's own (`/ask`,
`/model`, `/effort`, `/stop`, `/steer`, `/queue`, `/rename`, `/files`,
`/changes`, `/terminal`, `/new`, `/trace`, `/voice`, `/help`, …) and those of the agent
(for GitHub Copilot: `/compact`, `/review`, `/usage`, `/context`, `/plan`,
…). `/ask <question>` is a side question: it is answered from the
conversation but does not become part of it. The up arrow brings back
earlier messages; `?` lists the keyboard shortcuts and Ctrl/⌘ K jumps to
any session or action.

Your [routines](guide/routines.md) are in the same menu: `/` and the
name of one puts its prompt in the box.

A line that starts with `!` is not for the agent: `!git status` runs in the
session's folder, in your shell on that machine, and shows what it printed.
It needs no turn and can run while the agent works. The agent is told what
you ran and what it printed with your next message.

For what needs a real terminal there is **Terminal**, next to Files and
Changes: your own shell in the same folder. The agent is not told what you do
there. It ends when you close it or sign out, and after half an hour that you
do not look at it.

Paste a screenshot into the box (or drop a picture on it, or use the picture
button) to send it with your message.

## Reviewing what a session did

In **Changes**, point at a line and press the plus next to its number; in
**Files**, click a line number (or select lines and press Ctrl+Shift+M).
Write what should change. **Review** shows the comments collected so far
and sends them to the agent as one message that names the file and line of
each.

## Teaching Shepherd how you work

**Skills** holds the instructions Shepherd reads for particular kinds of
work — handing over work, reviewing, shipping. Change them or add your own;
Shepherd only reads a skill when a request calls for it, so they cost its
conversation nothing until then. Instructions that always apply go under
**Settings → Shepherd**, next to the default models.

## Voice

**Settings → Voice → Enable voice** downloads the speech models once (about
400 MB with the default models, into `<data-dir>/voice`) and loads them. After that, every
conversation has two extra buttons:

- the **microphone** dictates a message into the message box; assistant
  messages get a **read aloud** button;
- the **waveform** starts a hands-free conversation: just talk, and the reply
  is spoken sentence by sentence while it is still being written. Use it
  with Shepherd to start, check and steer sessions by voice. It goes on
  while you look at other sessions or pages; the navigation shows it and
  leads back.

In a conversation you interrupt as you would a person: talk over the reply
and it stops; the agent is told how far you heard it. A cough or a noise
does not cost the reply — it pauses and goes on. Saying "stop", clicking the
pulsing circle or pressing `S` ends the reading without a message; `M` turns
the microphone off. How long a pause ends your turn is a setting. Speaking
over the reply works best with headphones; on speakers it relies on the
browser's echo cancellation. The button always works.

| | Model | Notes |
| --- | --- | --- |
| Speech-to-text (default) | [Parakeet TDT-CTC 110M](https://huggingface.co/nvidia/parakeet-tdt_ctc-110m), int8 (CC-BY-4.0) | English, with punctuation. 10 s of speech in about 0.55 s on one thread (5% of a core). |
| Speech-to-text (choice) | [Parakeet TDT 0.6B v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3), 4-bit encoder (CC-BY-4.0) | 25 European languages, the most accurate. 10 s in about 2 s on one thread. |
| Text-to-speech (default) | [Supertonic 2](https://huggingface.co/Supertone/supertonic-2) (66M parameters, OpenRAIL-M) | 10 voices, 44.1 kHz. Roughly 0.15–0.25 s for a sentence. |
| Text-to-speech (choice) | [Kokoro 82M](https://huggingface.co/hexgrad/Kokoro-82M) v1.0 (Apache-2.0), with the [misaki](https://github.com/hexgrad/misaki) lexicon | More natural. 8 American English voices, 24 kHz. Roughly 1.5 s for a sentence on four threads; about 335 MB to download. |

They run through ONNX Runtime on the CPU (the prebuilt runtime needs AVX2);
loaded, recognition and synthesis together use about 570 MB of memory with
the default models; Parakeet 0.6B v3 adds about 400 MB and Kokoro about
450 MB (both chosen under Settings → Voice). Audio travels only between your browser and your server.
Known limits: the default recogniser understands English only and writes
numbers as digits;
the browser's microphone access needs HTTPS (or localhost). Build with
`scripts/build.sh --no-voice` to leave voice out entirely.
