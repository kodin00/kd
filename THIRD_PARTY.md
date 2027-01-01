<!-- Classification: PUBLIC -->
# Third-party notices

## T3 Code

kd takes its main idea from [T3 Code](https://github.com/pingdotgg/t3code): drive the coding agents people already pay for, side by side. How kd talks to each vendor's CLI was worked out by reading its source.

T3 Code is licensed under the MIT License:

> MIT License
>
> Copyright (c) 2026 T3 Tools Inc.
>
> Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:
>
> The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.
>
> THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

kd is not affiliated with or endorsed by T3 Tools Inc. T3 Code's name and branding belong to them, and so do the names of the agents kd drives to their vendors.

## Rust crates

`Cargo.lock` lists every crate compiled into kd. `deny.toml` lists the licences they may use, and `mise run audit` enforces it.
