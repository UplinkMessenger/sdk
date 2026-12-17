# The automod

Uplink's automod decides, for each message in a space, whether it is **shown**, **held** for a moderator, or
**blocked**; and whether a person's name is fit to show. It runs on every device that reads the space, since the relay
can't read a space's messages (they are sealed end to end). Every Uplink library and the app read the same lexicon
(`lexicon.json`) the same way, step by step as below, and answer `../vectors/automod.json` alike.

It is not a language model. It reads words, after undoing the usual ways of hiding them, and weighs what it finds.
Swearing on its own is let through; slurs, hate, death threats and urging someone to hurt themselves are blocked; other
threats, abuse aimed at someone, sexual harassment, scams and words with an everyday meaning too (`coon`, `fag`) are
held. A local model may then look over what was held (the app's on-device
Qwen, or one the SDK's dashboard talks to), but the automod stands on its own without one.

Edit `lexicon.json`, then `node automod/build.mjs` writes each language's copy (`--check` fails where one is stale).

## Levels

Each finding has a severity from 1 to 4. A space's level says what is held and what is blocked:

| level      | held at | blocked at |
|------------|---------|------------|
| `off`      | never   | never      |
| `relaxed`  | never   | 4          |
| `standard` | 3       | 4          | ← the default
| `strict`   | 2       | 3          |

The space's owner, and whoever may manage messages, are never held or blocked, and their messages are never looked at.

**By kind.** An owner may also set any of the kinds `slur`, `hate`, `threat`, `selfharm`, `harassment`, `sexual`,
`profanity` and `spam` to `allow`, `hold` or `block`, whatever the level does with it: a family circle blocks swearing,
a debate club lets insults through. A kind not set goes as the level says. `off` is still off.

## Reading a text

The lexicon each library reads is the one `build.mjs` writes: it adds `fold`, `drop` and `breaks` (worked out from
Unicode there, so every library reads alike whatever Unicode its language knows), and writes the lexicon's own words
(terms, sets, `allow`, `allowPhrases`, `negations`, `you`, combos) as a text's are read: their `drop` characters out and
their `fold` characters folded. Ranges are `[first, last]` code points, in order.

1. **Shown the other way round.** A text holding U+202E (right-to-left override) is read twice: as it is, and with what
   follows each U+202E, up to U+202C or a new line or the end, put the other way round (by code point; the U+202E and
   U+202C themselves stay, and are dropped next). The verdict of the two that is harder (by action, then severity)
   holds; for a name, either reading unfit makes it unfit.
2. **Characters**, one code point at a time: dropped where it is in a `drop` range (marks, format and invisible
   characters); else replaced by its `fold` entry where it has one (Unicode's other ways of writing a letter: `é`, `ｆ`,
   `𝐟`, `ⓕ`, `⒡`, `ſ`, `¹`, `ﬁ`, small capitals, `🅐`, `🇦`; Latin letters there come in lower case, other letters
   keep their case); else A–Z are lowered. Other letters keep their case for now.
3. **Links**: where `http://`, `https://` or `www.` stands at the start of the text or after a character that is not
   a–z or 0–9, it and everything after it up to the first code point outside U+0021–U+007E becomes ` httplink `, and
   is counted. Each link's runs of a–z and 0–9 are kept as its **linked words**: each read as a piece (below), looked
   for only in terms of severity 4, and only as the whole word (never inside one).
4. **Chunks**: a chunk is a run of chunk characters: a–z, 0–9, the `symbols` (`@$!|+*`), the `hiders` (characters that
   hide a letter or join two words: `_-.#?%•·'’` and the like), and any code point from U+00C0 up that is not in a
   `breaks` range (punctuation, symbols, emoji, spaces). Everything else ends a chunk.
5. **Each chunk**: one starting with `@` loses its leading `@`s and is counted as a mention (nothing left: dropped).
   Then hiders at its ends are trimmed, then any `!` at its end; nothing left: dropped. Its **pieces** are what lies
   between hiders; each piece, read as below, is one of the text's **words**, in order.
6. **A piece is read** several ways, each a **form** with the least severity of term it is looked for in (`min`):
   - its variants: first with every `**` and `||` taken out and then `*` and `|` trimmed from its ends (markup); then
     with only `*` trimmed from its ends; then as it is. Each variant read as follows, and a form already had at a lower
     or equal `min` is not had again; the first form of the first variant is the word's **plain** form;
   - a variant whose code points alternate a character not in `apart` and one in it (`*|+!`), always the same one,
     five or more in all, odd in number (`n*i*g*g*a`), is read as the characters between alone;
   - with a–z in it: each character becomes its `homoglyphs` entry (looked up as it is, then lowered), else its `leet`
     entry, else lowered — `min` 1; where it has a digit, also each character as its `homoglyphs` entry or lowered, the
     digits kept (`ss1488`) — 1; where it has a `*`, also read so with its `*`s taken out (`n*igger`) — 3; the
     **second** reading, `leet2` first then as before, then each `respell` pair replaced in order (`ki11` → `kill`,
     `niqqer` → `nigger`, `phag`, `vv`) — 3; the **loose** reading, the plain one with each `loose` letter replaced
     (`y` → `i`) — 4;
   - with no a–z: its `symbols` taken out and the rest lowered — 1; and where every character has a `homoglyphs`
     entry and that lowered reading is not in `allow`, each as its look-alike (`кіке` → `kike`) — 4.
   Lowering: A–Z (+0x20), Cyrillic U+0410–U+042F (+0x20) and U+0400–U+040F (+0x50), Greek U+0391–U+03A9 except U+03A2
   (+0x20). Nothing else.
7. **The other sequence**: the words again, but with each chunk that had pieces split by hiders as one word (its pieces
   run together, read with `min` 3; and the chunk with each hider as `*`, read with `min` 3), and each run of three or
   more one-character pieces in a row (each a–z, 0–9, a `leet` character or from U+00C0; not from such a chunk) as one
   word: their characters each read as in a word with a–z, run together; and their characters each lowered, run
   together — `min` 1 (`n i g g e r`, `n 1 g g e r`, `1 4 8 8`). A chunk dropped, or whose one piece reads as
   nothing, neither joins a run nor ends it. It is looked in only where it differs from the words.
8. **Allowed phrases**: wherever the plain forms of words in a row are one of the `allowPhrases` (`maine coon`,
   `spic and span`, `white power cable`, `die your hair`), those words are **cleared**: looked for in no term.
9. **Pairs**: each two words side by side in either sequence, neither cleared, their plain forms run together, `min` 4,
   whole only — looked for only in one-word terms with `x` of six letters or more (`nig ger`, `fag got`).

**Digits hiding vowels.** For a Latin piece with digits, the lowered run of spaced letters, or a pair (each word's
first form containing digits, otherwise its plain form), also try the following reading. Apply `respell` with the
digits retained. Compare runs against one-word `slur` terms of severity 4 with `x` and at least six letters. The
first letter must match, and at least three letters of the term must be visible. Repetition adds no extra evidence.
A digit may represent its usual `leet` letter or any vowel (`a e i o u`). Where a digit hides a vowel outside its
usual reading, restore the matched letters, keeping repeats and surrounding text so the allow list still applies.
This adds one form at `min` 3, or 4 for links and pairs. The plain reading stays the same.

## Matching

Letters may be repeated (`niiiigger`): a form is compared as runs of one letter. A form **fits** a term where its runs
are the term's runs, letter for letter, each at least as long as the term's (`coon` does not fit `con`; `niger` does not
fit `nigger`).

- **As a word**: the form is not in `allow`; its first runs fit the term's; and what is left after them is empty or one
  of the suffixes (`suffixes`, and the term's own `sx`).
- **Inside a word** (terms with `x`): the term's runs fit somewhere among the form's, the form not in `allow`; never in
  a form of `min` 4, a linked word or a pair.
- **Starred** (terms of severity 3 or more): the form holds a `*`, is as long as the term, has at least two characters
  that are not `*`, and every one is the term's or a `*` (`n*gger`).
- **A phrase** (a term with spaces): its words follow one another in the words, or the other sequence, or (severity 4)
  the linked words; each a form of the word there matching the pattern word as a word (default suffixes) or starred. A
  pattern word may be `a|b|c` (any of them), `{set}` (any word of that set in `sets`) or `*` (any word that has a form).
- **A phrase run together** (severity 3 or more, no `*` in it): a form is the phrase's words, one choice each, one
  after another exactly (no repeated letters), seven code points or more, with nothing after but one of the default
  suffixes (`killyourself`, `iwillkillyou`).
- Only forms with `min` at most the term's severity are looked at, and never those of a cleared word.
- **Taken back**: a find of a `negatable` kind (`selfharm`, `threat`) in the words or the other sequence, where the
  words just before where it starts have plain forms that are one of the `negations` (`dont`, `don t`, `never`), does not
  count there (`please don't kill yourself`, `never kys`).

## Weighing

- Each term with a severity above 0 found in the text counts once: a phrase as above; a word as a word, inside a word
  (`x`) or starred, in the words, the other sequence, the linked words (severity 4) and the pairs.
- Each `combos` entry counts where every `all` group has a plain form matching one of its words as a word, and no `none`
  group does.
- `limits`: that many links or more counts as spam, 2; that many mentions, spam, 3; any plain form of two code points or
  more said that many times, spam, 2.
- The space's own words: each of its `hold` words found counts as `custom`, 3; each `block` word, `custom`, 4. A word
  of its own is read as a text is: one word matches any form of the words or the other sequence as a word; several,
  forms of words in a row as those words exactly (no suffixes).
- **Aimed at someone**: where the text holds a mention or a plain form among the `you` words, each `harassment` finding
  below 3 weighs one more (never more than 3; one of 4 stays 4).
- The findings are put worst first (a stable sort, otherwise in the lexicon's order). The severity is the worst
  finding's. What becomes of the text is the hardest of what becomes of each finding: its kind's own setting where the
  owner set one, else the level's, by that finding's severity (block beats hold beats allow).

## Names

A name is read as a text is (both ways, where it holds U+202E), and its **forms** are every form of its words, of the
other sequence and of its linked words. The plain forms are also run together (`min` 1), as are each word's first
other form of `min` 1 (else its plain one) and each word's first form of `min` 3 (else its plain one). The joined
alternate of `min` 1 is also checked with digits hiding vowels as above (`min` 3). A word an allowed phrase cleared
("maine coon") is left out of all of them, as it is in a message. Going through the terms in the lexicon's order, the first that matches makes the name unfit, with its
kind (a kind set to `allow` is passed over; a term of severity 0 is looked at as if 1):

- a term with `n` and no `{set}`, spaces taken out: where it is `sub` and four code points or more, inside a form of
  `min` below 4 (or starred inside one: a stretch as long as it, starred, for severity 3 or more), or as a word of a form
  of `min` 4; otherwise as a word of a form, or starred (severity 3 or more);
- a phrase of severity 4 run together inside a form (`killalljews`, `jewsarerats`): from some code point on, one choice
  of each pattern word after another, seven code points or more;
- or one of the space's `block` words (read, plain forms run together) fits inside a form.

Where the level is `off`, or the space has names left alone, every name is fit. An unfit name is shown as `Member`
and the first four letters of the person's id.

## On the wire

The rules and the approvals are signed and kept beside the roster, as a space's description is; an older build passes
over them.

- **Rules**: `{t: "automod", a: {r: {l, b, h, n, ai, cat}, v, by, k, s, e, es}}`, kept. `l` the level, `b` and `h` the space's own
  blocked and held words (200 at most, 64 characters each), `n` whether names are looked at, `ai` what a local model
  reviewing held messages may do (`off`, `suggest`, `act`), `cat` each kind set (`{"threat": "block"}`): written only
  where one is, after `ai`, its kinds in the order above; a reader keeps only those kinds and actions. Signed over `ghost-hangout automod|` and the JSON
  `{c: <the chat room>, r, v, by, k}`, then `e` and `es` where there is an epoch, in that order, by the owner or an admin; `r` as a reader reads it back (words
  trimmed as JavaScript's `trim` does, cut to 64 code points, the first 200 kept), so sign it so. The later epoch
  wins, then the newest version; at the same version, the signature that sorts last. Rules signed rightly by someone the roster doesn't yet
  make an admin are kept aside (each signer's newest, eight signers at most, the first heard going first) and the newest
  of them taken with the roster that trusts its signer: an admin's rules may come before the roster that makes them
  one, and one per signer so nobody's own keep them out.
- **Epochs**: only the owner starts one. `e` is its number, 1 or more, and `es` the owner's signature (128 hex) over
  `ghost-hangout automod epoch|<the owner's key, hex>|<the chat room>|<e>`; rules without both are of epoch 0, and
  rules with only one aren't read. The owner always starts a new one: `e` is the time in milliseconds, or one more than
  the `e` held where that is later, and `v` is 1. An admin writes the `e` and `es` held, and one more than the `v` held;
  at the highest `v` only the owner can set the rules. So no admin can keep the owner from setting them.
- **An admin no more**: where a new roster doesn't let the signer of the rules held set them, they are let go: the newest
  of those kept aside that it does let is taken, else the default holds. The owner then sets them again; another admin
  goes on from the `e`, `es` and `v` let go.
- **Numbers**: `v`, `e`, `amv` and `ame` are JSON integers (no `.` or exponent) up to 2^53 − 1, `v` from 1; `m` is 1 to 64
  characters. Anything else isn't read (`../PROTOCOL.md`).
- **Letting a message through**: `{t: "amok", a: {m, e, by, k, h, s}}`, kept: message `m` as it stood when edited at `e`
  (0: never edited), where what the automod reads of it (below) has the SHA-256 `h` (64 hex, of its UTF-8). Signed over `ghost-hangout automod ok|`
  and `{c, m, e, by, k, h}`. For a message that is here at the same `e` with other words it isn't kept. It counts where its signer is the
  owner, or may manage messages and outranks the writer. An edit after `e` is looked at again. One is kept for each
  signer of a message (their newest), eight signers a message at most, and the message is let through where any of
  them counts; one that doesn't count for a writer who is here is not kept, so nobody stands in a moderator's way by
  approving first. (Approvals of a message not yet here can't be weighed: eight signers' can push out an earlier one,
  which comes again with the moderator's kept `amok` and their `amoks`.)
- **What is read of a message**, and approved, in this order: its words; a poll's answers (`pl.o`) and then the files'
  names (`n` of each in `a`), of each list the first ten entries, those that are strings, trimmed as `../PROTOCOL.md`
  says; then for each card its title (its kind where it has none, as that is shown then), description, footer, facts
  (`name value`, or the value alone) and its buttons' labels, as the cards are read. Empty parts are left out and the
  rest joined with a line feed. Held by `texts` in `../vectors/automod.json`.
- **Catching up**: whoever answers a `sync?` hands on held messages with the rest, then the approvals of what it handed
  on (`{t: "amoks", to, a: [...]}`, a hundred at a time, each still signed by its moderator), and the rules where the
  asker's `ame` and `amv` (the epoch and version they hold) are older. A new roster looks at what is held again.
- **Sending**: what would be blocked is not sent. What would be held is sent, and its writer is shown it, marked held.
  An edit alike: into what would be blocked, refused; into what would be held, made, and marked held.
