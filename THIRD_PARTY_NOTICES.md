# RigelCut third-party notices

RigelCut's license does not replace the licenses of third-party material. This
notice covers the Rust dependency lockfile and the fonts embedded in the desktop
release builds. System libraries and system fonts are provided by the operating
system and are not bundled by RigelCut.

## Bundled fonts

RigelCut embeds Hack Regular for SVG text fallback, material test labels, and
toolpath preview labels. The desktop interface uses the built-in fonts from
`epaint_default_fonts` 0.38.0:

| Font | Upstream terms |
| --- | --- |
| Hack Regular | MIT (Source Foundry), Bitstream Vera license (Bitstream Vera Sans Mono), and public-domain DejaVu contributions |
| Ubuntu Light | Copyright 2011 Canonical Ltd.; Ubuntu Font Licence 1.0 |
| egui icons (subset of emoji-icon-font) | MIT (John Slegers) |

Noto Emoji and the full emoji-icon-font are present in the upstream crate's
source distribution but are not included in the desktop binary because the
`monochrome_emoji_fonts` feature is disabled.

## Rust crates

The following inventory was generated from `cargo metadata --locked --format-version 1`.
It includes platform-specific and build-time dependencies from `Cargo.lock`;
not every entry is linked into every release. License expressions are those
declared by upstream crates.

For alternative licenses, use a GPLv3-compatible option when distributing a
GPL build (for example, Apache-2.0 for `self_cell` and MIT for `unescaper`).
`option-ext` and `serialport` are MPL-2.0; the MPL terms still apply to their
covered files. Review the applicable dependency terms when distributing a build
under either RigelCut licensing option.

### (MIT OR Apache-2.0) AND NCSA

- libfuzzer-sys 0.4.13

### (MIT OR Apache-2.0) AND OFL-1.1 AND Ubuntu-font-1.0

- epaint_default_fonts 0.38.0

### (MIT OR Apache-2.0) AND Unicode-3.0

- unicode-ident 1.0.27
- unicode-properties 0.1.5

### 0BSD

- doctest-file 1.1.1
- recvmsg 1.0.0

### 0BSD OR Apache-2.0

- interprocess 2.4.11

### 0BSD OR MIT OR Apache-2.0

- adler2 2.0.1

### Apache-2.0

- ab_glyph 0.2.33
- ab_glyph_rasterizer 0.1.10
- accesskit_winit 0.34.3
- codespan-reporting 0.13.1
- gethostname 1.1.0
- gl_generator 0.14.0
- glutin 0.32.3
- glutin_egl_sys 0.7.1
- glutin_glx_sys 0.6.1
- glutin_wgl_sys 0.6.1
- khronos_api 3.1.0
- owned_ttf_parser 0.25.3
- spirv 0.4.0+sdk-1.4.341.0
- unicode-general-category 1.1.0
- winit 0.30.13

### Apache-2.0 AND ISC

- ring 0.17.14

### Apache-2.0 AND MIT

- dpi 0.1.2

### Apache-2.0 OR GPL-2.0-only

- self_cell 1.3.0

### Apache-2.0 OR MIT

- async-channel 2.5.0
- async-executor 1.14.1
- async-io 2.6.0
- async-lock 3.5.0
- async-process 2.6.0
- async-signal 0.2.15
- async-task 4.8.0
- atomic-waker 1.1.2
- atspi 0.29.0
- atspi-common 0.13.0
- atspi-proxies 0.13.0
- autocfg 1.5.1
- bit-set 0.10.0
- bit-vec 0.9.1
- blocking 1.7.0
- color 0.3.3
- concurrent-queue 2.5.0
- equivalent 1.0.3
- event-listener 5.4.2
- event-listener-strategy 0.5.4
- fastrand 2.5.0
- fearless_simd 1.3.0
- fearless_simd_macros 0.1.0
- filtra_types 0.1.1
- fontique 0.13.0
- futures-lite 2.7.0
- glifo 0.5.0
- idna_adapter 1.2.2
- indexmap 2.15.0
- kurbo 0.13.1
- linebender_resource_handle 0.1.1
- mdns-sd 0.22.1
- no_std_io2 0.9.4
- nohash-hasher 0.2.0
- parking 2.2.1
- parlance 0.1.2
- peniko 0.6.1
- pin-project 1.2.0
- pin-project-internal 1.2.0
- pin-project-lite 0.2.19
- polling 3.12.0
- portable-atomic 1.15.0
- portable-atomic-util 0.2.8
- rustc-hash 2.1.4
- simd_cesu8 1.2.1
- simplecss 0.2.2
- svgtypes 0.16.2
- usvg 0.51.0
- utf8_iter 1.1.0
- utf_types 1.0.0
- uuid 1.29.3
- vello_common 0.4.0
- vello_cpu 0.4.0
- zeroize 1.9.2

### Apache-2.0 OR ISC OR MIT

- rustls 0.23.49

### Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT

- linux-raw-sys 0.12.1
- linux-raw-sys 0.4.15
- rustix 0.38.44
- rustix 1.1.6
- wasi 0.11.1+wasi-snapshot-preview1
- wasip2 1.0.4+wasi-0.2.12
- wit-bindgen 0.57.1

### Apache-2.0/MIT

- flume 0.12.0
- rustc-hash 1.1.0

### BSD-2-Clause

- arrayref 0.3.9
- av1-grain 0.2.5
- rav1e 0.8.1
- v_frame 0.3.9

### BSD-2-Clause OR Apache-2.0 OR MIT

- zerocopy 0.8.66
- zerocopy-derive 0.8.66

### BSD-2-Clause OR MIT OR Apache-2.0

- mach2 0.4.3

### BSD-3-Clause

- avif-serialize 0.8.9
- exr 1.74.3
- lebe 0.5.3
- ravif 0.13.0
- subtle 2.6.1
- tiny-skia 0.11.4
- tiny-skia-path 0.11.4
- tiny-skia-path 0.12.0

### BSD-3-Clause OR Apache-2.0

- moxcms 0.8.2
- pxfm 0.2.1

### BSD-3-Clause OR MIT OR Apache-2.0

- num_enum 0.7.6
- num_enum_derive 0.7.6

### BSL-1.0

- clipboard-win 5.5.0
- error-code 3.4.0

### CC0-1.0 OR Apache-2.0

- imgref 1.12.3

### CDLA-Permissive-2.0

- webpki-roots 1.0.12

### ISC

- libloading 0.8.9
- rustls-webpki 0.103.17
- untrusted 0.9.0

### MIT

- aligned-vec 0.6.4
- android-properties 0.2.2
- arg_enum_proc_macro 0.3.4
- av-scenechange 0.14.1
- block2 0.5.1
- block2 0.6.2
- built 0.8.1
- bytes 1.12.2
- calloop 0.13.0
- calloop 0.14.5
- calloop-wayland-source 0.3.0
- calloop-wayland-source 0.4.2
- cfg_aliases 0.2.2
- color_quant 1.1.0
- combine 4.6.10
- crunchy 0.2.4
- dispatch 0.2.0
- dlib 0.5.3
- endi 1.1.1
- equator 0.4.2
- equator-macro 0.4.2
- fax 0.2.7
- float-cmp 0.9.0
- fontconfig-parser 0.5.9
- fontdb 0.24.0
- glutin-winit 0.5.0
- harfrust 0.15.0
- harfrust 0.16.2
- i_float 5.0.0
- i_key_sort 0.12.0
- i_shape 5.0.0
- i_tree 0.20.0
- imagesize 0.15.0
- interpolate_name 0.2.4
- libm 0.2.16
- libredox 0.1.25
- libudev 0.3.0
- libudev-sys 0.1.4
- loop9 0.1.5
- maybe-rayon 0.1.1
- memoffset 0.9.1
- mio 1.2.6
- new_debug_unreachable 1.0.6
- nix 0.26.4
- nom 8.0.0
- noop_proc_macro 0.3.0
- objc-sys 0.3.5
- objc2 0.5.3
- objc2 0.6.5
- objc2-app-kit 0.2.2
- objc2-cloud-kit 0.2.2
- objc2-contacts 0.2.2
- objc2-core-data 0.2.2
- objc2-core-image 0.2.2
- objc2-core-location 0.2.2
- objc2-encode 4.1.0
- objc2-foundation 0.2.2
- objc2-foundation 0.3.2
- objc2-link-presentation 0.2.2
- objc2-metal 0.2.2
- objc2-quartz-core 0.2.2
- objc2-symbols 0.2.2
- objc2-ui-kit 0.2.2
- objc2-uniform-type-identifiers 0.2.2
- objc2-user-notifications 0.2.2
- orbclient 0.3.55
- ordered-float 5.5.1
- os_pipe 1.2.4
- phf 0.14.0
- phf_generator 0.14.0
- phf_macros 0.14.0
- phf_shared 0.14.0
- pico-args 0.5.0
- quick-xml 0.41.0
- redox_syscall 0.4.1
- redox_syscall 0.5.18
- redox_syscall 0.9.5
- redox_users 0.5.3
- rfd 0.18.0
- rgb 0.8.53
- sctk-adwaita 0.10.1
- simd-adler32 0.3.10
- simd_helpers 0.1.1
- slab 0.4.12
- smithay-client-toolkit 0.19.2
- smithay-client-toolkit 0.20.0
- smithay-clipboard 0.7.3
- socket-pktinfo 0.4.3
- spin 0.9.9
- strict-num 0.1.1
- synstructure 0.14.0
- tiff 0.11.3
- tokio 1.54.2
- tokio-macros 2.7.2
- tracing 0.1.44
- tracing-attributes 0.1.32
- tracing-core 0.1.37
- tree_magic_mini 3.2.2
- uds_windows 1.2.1
- wayland-backend 0.3.17
- wayland-client 0.31.15
- wayland-csd-frame 0.3.0
- wayland-cursor 0.31.14
- wayland-protocols 0.32.13
- wayland-protocols-experimental 20250721.0.1
- wayland-protocols-misc 0.3.12
- wayland-protocols-plasma 0.3.12
- wayland-protocols-wlr 0.3.12
- wayland-scanner 0.31.11
- wayland-sys 0.31.11
- winnow 1.0.5
- x11-dl 2.21.0
- xcursor 0.3.12
- xkbcommon-dl 0.4.2
- xml-rs 0.8.29
- xmlwriter 0.1.0
- y4m 0.8.0
- yeslogic-fontconfig-sys 6.0.2
- zbus 5.19.0
- zbus-lockstep 0.5.2
- zbus-lockstep-macros 0.5.2
- zbus_macros 5.19.0
- zbus_names 4.3.5
- zbus_xml 5.2.1
- zcheapstr 1.4.0
- zmij 1.0.23
- zvariant 5.15.1
- zvariant_derive 5.15.1
- zvariant_utils 4.2.0

### MIT / Apache-2.0

- cgl 0.3.2
- io-kit-sys 0.4.1

### MIT OR Apache-2.0

- accesskit 0.25.2
- accesskit_atspi_common 0.21.2
- accesskit_consumer 0.39.3
- accesskit_ios 0.3.0
- accesskit_macos 0.27.3
- accesskit_unix 0.24.2
- accesskit_windows 0.35.3
- ahash 0.8.17
- aligned 0.4.3
- allocator-api2 0.2.22
- android-activity 0.6.1
- android_system_properties 0.1.7
- anyhow 1.0.105
- arbitrary 1.5.0
- arboard 3.7.0
- arrayvec 0.7.9
- as-raw-xcb-connection 1.0.1
- as-slice 0.2.1
- ash 0.38.0+1.3.281
- async-broadcast 0.7.2
- async-recursion 1.2.0
- async-trait 0.1.92
- base64 0.23.1
- bit_field 0.10.4
- bitflags 2.13.2
- bumpalo 3.20.4
- cc 1.14.0
- cfg-if 1.0.5
- core-foundation 0.10.1
- core-foundation 0.9.4
- core-foundation-sys 0.8.7
- core-graphics 0.23.2
- core-graphics-types 0.1.3
- crc32fast 1.5.6
- crossbeam-deque 0.8.8
- crossbeam-epoch 0.9.21
- crossbeam-utils 0.8.23
- data-url 0.3.2
- dirs 6.0.0
- dirs-sys 0.5.0
- displaydoc 0.2.7
- document-features 0.2.12
- ecolor 0.38.0
- eframe 0.38.0
- egui 0.38.0
- egui-wgpu 0.38.0
- egui-winit 0.38.0
- egui_glow 0.38.0
- egui_system_font_provider 0.38.0
- either 1.19.0
- emath 0.38.0
- enumflags2 0.7.12
- enumflags2_derive 0.7.12
- epaint 0.38.0
- errno 0.3.15
- euclid 0.22.14
- fdeflate 0.3.7
- find-msvc-tools 0.1.18
- fixedbitset 0.5.9
- flate2 1.1.11
- font-types 0.12.7
- form_urlencoded 1.2.3
- futures-core 0.3.34
- futures-io 0.3.34
- futures-macro 0.3.34
- futures-sink 0.3.34
- futures-task 0.3.34
- futures-util 0.3.34
- getrandom 0.2.17
- getrandom 0.3.4
- getrandom 0.4.4
- gif 0.14.2
- gpu-allocator 0.28.0
- half 2.7.1
- hashbrown 0.15.5
- hashbrown 0.16.1
- hashbrown 0.17.2
- hermit-abi 0.5.3
- hex 0.4.3
- http 1.6.0
- httparse 1.10.1
- i_overlay 9.3.0
- idna 1.1.0
- image 0.25.10
- image-webp 0.2.5
- itertools 0.14.0
- itertools 0.15.0
- itoa 1.0.19
- jni 0.22.4
- jni-macros 0.22.4
- jni-sys 0.3.1
- jni-sys 0.4.1
- jni-sys-macros 0.4.1
- jobserver 0.1.35
- js-sys 0.3.107
- libc 0.2.191
- litrs 1.1.0
- lock_api 0.4.14
- log 0.4.35
- memmap2 0.9.12
- multiversion 0.8.1
- multiversion-macros 0.8.1
- naga 30.0.2
- naga-types 30.0.2
- ndk 0.9.0
- ndk-context 0.1.1
- ndk-sys 0.6.0+11769913
- num-bigint 0.4.8
- num-derive 0.4.2
- num-integer 0.1.47
- num-rational 0.4.2
- num-traits 0.2.19
- once_cell 1.21.4
- ordered-stream 0.2.0
- parking_lot 0.12.5
- parking_lot_core 0.9.12
- paste 1.0.15
- pastey 0.1.1
- percent-encoding 2.3.2
- petgraph 0.8.3
- piper 0.2.5
- pkg-config 0.3.34
- png 0.18.1
- poll-promise 0.3.0
- pollster 1.0.3
- polycool 0.4.0
- ppv-lite86 0.2.21
- presser 0.3.1
- proc-macro-crate 3.5.0
- proc-macro2 1.0.107
- profiling 1.0.18
- profiling-procmacros 1.0.18
- quote 1.0.47
- rand 0.9.5
- rand_chacha 0.9.0
- rand_core 0.9.5
- range-alloc 0.1.5
- raw-window-metal 1.1.0
- rayon 1.12.0
- rayon-core 1.13.0
- read-fonts 0.46.0
- read-fonts 0.47.0
- renderdoc-sys 1.1.0
- roxmltree 0.21.3
- rustc_version 0.4.1
- rustls-pki-types 1.16.0
- rustversion 1.0.23
- scopeguard 1.2.0
- semver 1.0.28
- serde 1.0.230
- serde_core 1.0.230
- serde_derive 1.0.230
- serde_json 1.0.157
- serde_repr 0.1.21
- shlex 2.0.1
- signal-hook-registry 1.4.9
- simdutf8 0.1.5
- siphasher 1.0.5
- skrifa 0.49.0
- skrifa 0.50.0
- smallvec 1.16.6
- smol_str 0.2.2
- socket2 0.6.7
- stable_deref_trait 1.2.1
- static_assertions 1.1.0
- syn 2.0.119
- syn 3.0.10
- sys-locale 0.3.2
- target-features 0.1.6
- tempfile 3.27.0
- thiserror 1.0.69
- thiserror 2.0.21
- thiserror-impl 1.0.69
- thiserror-impl 2.0.21
- toml_datetime 1.1.3+spec-1.1.0
- toml_edit 0.25.21+spec-1.1.0
- toml_parser 1.1.7+spec-1.1.0
- ttf-parser 0.25.1
- unicode-bidi 0.3.18
- unicode-script 0.5.9
- unicode-segmentation 1.14.0
- unicode-width 0.2.3
- ureq 3.6.0
- ureq-proto 0.7.2
- url 2.5.9
- utf8-zero 0.8.1
- wasm-bindgen 0.2.130
- wasm-bindgen-futures 0.4.80
- wasm-bindgen-macro 0.2.130
- wasm-bindgen-macro-support 0.2.130
- wasm-bindgen-shared 0.2.130
- web-sys 0.3.107
- web-time 1.1.0
- webbrowser 1.2.8
- weezl 0.1.12
- wgpu 30.0.2
- wgpu-core 30.0.2
- wgpu-core-deps-apple 30.0.2
- wgpu-core-deps-emscripten 30.0.2
- wgpu-core-deps-wasm 30.0.2
- wgpu-core-deps-windows-linux-android 30.0.2
- wgpu-hal 30.0.2
- wgpu-naga-bridge 30.0.2
- wgpu-types 30.0.2
- widestring 1.2.1
- windows 0.62.2
- windows-collections 0.3.2
- windows-core 0.62.2
- windows-future 0.3.2
- windows-implement 0.60.2
- windows-interface 0.59.3
- windows-link 0.101.0
- windows-link 0.2.1
- windows-numerics 0.3.1
- windows-result 0.4.1
- windows-strings 0.5.1
- windows-sys 0.101.0
- windows-sys 0.52.0
- windows-sys 0.59.0
- windows-sys 0.61.2
- windows-targets 0.52.6
- windows-threading 0.2.1
- windows_aarch64_gnullvm 0.52.6
- windows_aarch64_msvc 0.52.6
- windows_i686_gnu 0.52.6
- windows_i686_gnullvm 0.52.6
- windows_i686_msvc 0.52.6
- windows_x86_64_gnu 0.52.6
- windows_x86_64_gnullvm 0.52.6
- windows_x86_64_msvc 0.52.6
- wl-clipboard-rs 0.9.5
- x11rb 0.13.2
- x11rb-protocol 0.13.2

### MIT OR Apache-2.0 OR LGPL-2.1-or-later

- r-efi 5.3.0
- r-efi 7.2.0

### MIT OR Apache-2.0 OR Zlib

- cursor-icon 1.2.0
- glow 0.17.0
- raw-window-handle 0.6.2
- xkeysym 0.2.1
- zune-core 0.5.4
- zune-inflate 0.2.54
- zune-jpeg 0.5.15

### MIT OR BSD-3-Clause

- if-addrs 0.15.0

### MIT OR GPL-3.0-only

- unescaper 0.1.10

### MIT OR Zlib OR Apache-2.0

- miniz_oxide 0.8.9
- miniz_oxide 0.9.1

### MIT/Apache-2.0

- bitflags 1.3.2
- bitstream-io 4.10.0
- downcast-rs 1.2.1
- foreign-types 0.5.0
- foreign-types-macros 0.2.4
- foreign-types-shared 0.3.1
- guillotiere 0.7.0
- khronos-egl 6.0.0
- plain 0.2.3
- qoi 0.4.1
- quick-error 2.0.1
- scoped-tls 1.0.1
- send_wrapper 0.6.0
- type-map 0.5.1
- unicode-vo 0.1.0
- version_check 0.9.5

### MPL-2.0

- option-ext 0.2.0
- serialport 4.10.1

### Unicode-3.0

- icu_collections 2.4.0
- icu_locale_core 2.4.0
- icu_normalizer 2.4.0
- icu_normalizer_data 2.4.0
- icu_properties 2.4.0
- icu_properties_data 2.4.0
- icu_provider 2.4.0
- litemap 0.8.3
- potential_utf 0.1.6
- tinystr 0.8.5
- writeable 0.6.4
- yoke 0.8.4
- yoke-derive 0.8.4
- zerofrom 0.1.8
- zerofrom-derive 0.1.8
- zerotrie 0.2.5
- zerovec 0.11.9
- zerovec-derive 0.11.7

### Unlicense OR MIT

- byteorder-lite 0.1.0
- memchr 2.8.4
- termcolor 1.4.1
- winapi-util 0.1.11

### Unlicense/MIT

- same-file 1.0.6
- walkdir 2.5.1

### Zlib

- foldhash 0.1.5
- foldhash 0.2.0
- slotmap 1.1.1
- zlib-rs 0.6.9

### Zlib OR Apache-2.0 OR MIT

- bytemuck 1.25.2
- bytemuck_derive 1.12.1
- dispatch2 0.3.1
- objc2-app-kit 0.3.2
- objc2-core-foundation 0.3.2
- objc2-core-graphics 0.3.2
- objc2-core-services 0.3.2
- objc2-core-text 0.3.2
- objc2-io-surface 0.3.2
- objc2-metal 0.3.2
- objc2-quartz-core 0.3.2
- objc2-security 0.3.2
- objc2-ui-kit 0.3.2
- objc2-uniform-type-identifiers 0.3.2
- tinyvec 1.13.3

## Bundled font license texts

### Hack-Regular.txt

```text
The work in the Hack project is Copyright 2018 Source Foundry Authors and licensed under the MIT License

The work in the DejaVu project was committed to the public domain.

Bitstream Vera Sans Mono Copyright 2003 Bitstream Inc. and licensed under the Bitstream Vera License with Reserved Font Names "Bitstream" and "Vera"
MIT License

Copyright (c) 2018 Source Foundry Authors

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
BITSTREAM VERA LICENSE

Copyright (c) 2003 by Bitstream, Inc. All Rights Reserved. Bitstream Vera is a trademark of Bitstream, Inc.

Permission is hereby granted, free of charge, to any person obtaining a copy of the fonts accompanying this license ("Fonts") and associated documentation files (the "Font Software"), to reproduce and distribute the Font Software, including without limitation the rights to use, copy, merge, publish, distribute, and/or sell copies of the Font Software, and to permit persons to whom the Font Software is furnished to do so, subject to the following conditions:

The above copyright and trademark notices and this permission notice shall be included in all copies of one or more of the Font Software typefaces.

The Font Software may be modified, altered, or added to, and in particular the designs of glyphs or characters in the Fonts may be modified and additional glyphs or characters may be added to the Fonts, only if the fonts are renamed to names not containing either the words "Bitstream" or the word "Vera".

This License becomes null and void to the extent applicable to Fonts or Font Software that has been modified and is distributed under the "Bitstream Vera" names.

The Font Software may be sold as part of a larger software package but no copy of one or more of the Font Software typefaces may be sold by itself.

THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL BITSTREAM OR THE GNOME FOUNDATION BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM OTHER DEALINGS IN THE FONT SOFTWARE.

Except as contained in this notice, the names of Gnome, the Gnome Foundation, and Bitstream Inc., shall not be used in advertising or otherwise to promote the sale, use or other dealings in this Font Software without prior written authorization from the Gnome Foundation or Bitstream Inc., respectively. For further information, contact: fonts at gnome dot org.
```

### UFL.txt

```text
-------------------------------
UBUNTU FONT LICENCE Version 1.0
-------------------------------

PREAMBLE
This licence allows the licensed fonts to be used, studied, modified and
redistributed freely. The fonts, including any derivative works, can be
bundled, embedded, and redistributed provided the terms of this licence
are met. The fonts and derivatives, however, cannot be released under
any other licence. The requirement for fonts to remain under this
licence does not require any document created using the fonts or their
derivatives to be published under this licence, as long as the primary
purpose of the document is not to be a vehicle for the distribution of
the fonts.

DEFINITIONS
"Font Software" refers to the set of files released by the Copyright
Holder(s) under this licence and clearly marked as such. This may
include source files, build scripts and documentation.

"Original Version" refers to the collection of Font Software components
as received under this licence.

"Modified Version" refers to any derivative made by adding to, deleting,
or substituting -- in part or in whole -- any of the components of the
Original Version, by changing formats or by porting the Font Software to
a new environment.

"Copyright Holder(s)" refers to all individuals and companies who have a
copyright ownership of the Font Software.

"Substantially Changed" refers to Modified Versions which can be easily
identified as dissimilar to the Font Software by users of the Font
Software comparing the Original Version with the Modified Version.

To "Propagate" a work means to do anything with it that, without
permission, would make you directly or secondarily liable for
infringement under applicable copyright law, except executing it on a
computer or modifying a private copy. Propagation includes copying,
distribution (with or without modification and with or without charging
a redistribution fee), making available to the public, and in some
countries other activities as well.

PERMISSION & CONDITIONS
This licence does not grant any rights under trademark law and all such
rights are reserved.

Permission is hereby granted, free of charge, to any person obtaining a
copy of the Font Software, to propagate the Font Software, subject to
the below conditions:

1) Each copy of the Font Software must contain the above copyright
notice and this licence. These can be included either as stand-alone
text files, human-readable headers or in the appropriate machine-
readable metadata fields within text or binary files as long as those
fields can be easily viewed by the user.

2) The font name complies with the following:
(a) The Original Version must retain its name, unmodified.
(b) Modified Versions which are Substantially Changed must be renamed to
avoid use of the name of the Original Version or similar names entirely.
(c) Modified Versions which are not Substantially Changed must be
renamed to both (i) retain the name of the Original Version and (ii) add
additional naming elements to distinguish the Modified Version from the
Original Version. The name of such Modified Versions must be the name of
the Original Version, with "derivative X" where X represents the name of
the new work, appended to that name.

3) The name(s) of the Copyright Holder(s) and any contributor to the
Font Software shall not be used to promote, endorse or advertise any
Modified Version, except (i) as required by this licence, (ii) to
acknowledge the contribution(s) of the Copyright Holder(s) or (iii) with
their explicit written permission.

4) The Font Software, modified or unmodified, in part or in whole, must
be distributed entirely under this licence, and must not be distributed
under any other licence. The requirement for fonts to remain under this
licence does not affect any document created using the Font Software,
except any version of the Font Software extracted from a document
created using the Font Software may only be distributed under this
licence.

TERMINATION
This licence becomes null and void if any of the above conditions are
not met.

DISCLAIMER
THE FONT SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO ANY WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
COPYRIGHT, PATENT, TRADEMARK, OR OTHER RIGHT. IN NO EVENT SHALL THE
COPYRIGHT HOLDER BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
INCLUDING ANY GENERAL, SPECIAL, INDIRECT, INCIDENTAL, OR CONSEQUENTIAL
DAMAGES, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF THE USE OR INABILITY TO USE THE FONT SOFTWARE OR FROM OTHER
DEALINGS IN THE FONT SOFTWARE.
```

### emoji-icon-font-mit-license.txt

```text
MIT License

Copyright (c) 2014 John Slegers

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and associated documentation files (the "Software"), to deal in the Software without restriction, including without limitation the rights to use, copy, modify, merge, publish, distribute, sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```
