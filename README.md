# CodeStory

**Retired on December 13, 2026.** [Download 0.17.7](https://github.com/TheGreenCedar/CodeStory/releases/tag/v0.17.7), the final release.
The source and documentation remain available. There will be no further updates or security fixes.

## Why I retired CodeStory

I wanted an agent opening a repository for the first time to have the
advantage of someone who’d worked there for six months. CodeStory built a
local map so the agent could see where a function lived, who called it,
and which tests might break if it changed.

I assumed that once CodeStory found the right code, the agent could skip
the search. Often the agent asked CodeStory, searched the repository,
and opened the files anyway. Both searches cost tokens.

For me, this was a small example of Rich Sutton’s [*The Bitter Lesson*](https://www.cs.utexas.edu/~eunsol/courses/data/bitter_lesson.pdf).
While I was teaching CodeStory how to navigate a codebase, the models got
much better at figuring out what to read and how to check their work with
ordinary tools. For the work I tested, I’d use the agent on its own today.

## Evaluation

The [original benchmark](https://github.com/TheGreenCedar/CodeStory/blob/v0.17.7/README.md#evaluation)
reported 91% fewer tokens on architecture questions. That test allowed no
further source reads after CodeStory returned its results. In everyday use,
the agent decides when it has seen enough.

So I [compared complete engineering jobs](https://github.com/TheGreenCedar/CodeStory/pull/2591#issuecomment-6354815849)
across 12 public repositories. Each setup attempted the same 72 jobs.
The token totals below cover the 67 that all three finished correctly.

| Setup | Correct out of 72 | Tokens on the same 67 jobs |
| --- | ---: | ---: |
| Codex alone | 68 | 18,449,900 |
| Codex with CodeStory 0.17.7 | 69 | 24,656,388 |
| Codex with a 0.18 development build | 71 | 24,681,994 |

The 0.18 build got two more jobs right than 0.17.7. It used about the same
number of tokens on the shared successes and 34% more than Codex alone.
I couldn’t reliably save people work by asking them to install CodeStory.

## Using 0.17.7

[Downloads and checksums](https://github.com/TheGreenCedar/CodeStory/releases/tag/v0.17.7) · [User guides](docs/users/README.md) · [Troubleshooting](docs/users/troubleshooting.md) · [Apache 2.0 license](LICENSE)

<details>
<summary>Platforms at the time of the final release</summary>

<!-- codestory-public-support:start -->
| Platform | Release support |
| --- | --- |
| macOS 15+ on Apple Silicon | Supported with Metal |
| Windows x64 | Supported with Vulkan |
| Linux x64 | Supported with Vulkan |
| CPU-only Windows and Linux | Unsupported |
| Intel Mac | Unsupported |
| Windows ARM | Unsupported |
<!-- codestory-public-support:end -->

</details>
