# Third-party notices

gpt-image's file handling, settings, HTTP transport, error mapping and doctor are adapted from
imagine (grok-imagine-cli), whose modules are Rust translations of
[grokcli](https://github.com/ele-yufo/grokcli), used under the MIT License below.

No code is copied from these projects; their findings informed the design and were checked with
our own probe before use:

- [yuji-hatakeyama/opencode-gpt-imagegen](https://github.com/yuji-hatakeyama/opencode-gpt-imagegen)
  (MIT): which request fields Codex's image backend honours, and the prompt sentence that sets
  the size.
- [jdmnk/codex-imagegen-cli](https://github.com/jdmnk/codex-imagegen-cli) (Apache-2.0): calling
  Codex's image endpoints with a ChatGPT sign-in, refresh under a lock, retries.
- [leeguooooo/image-use](https://github.com/leeguooooo/image-use) (MIT): the Codex path for images.

```
MIT License

Copyright (c) 2026 Fo Yu

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
