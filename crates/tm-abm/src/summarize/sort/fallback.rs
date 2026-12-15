//! Scalar simulation of the reference NumPy wheel's MSVC 19.29 std::sort.
//! Microsoft STL VS2019 16.10, commit 8eca13a3bfd44300c848bb93153cded88168aea4.
//! https://github.com/microsoft/STL/blob/8eca13a3bfd44300c848bb93153cded88168aea4/stl/inc/algorithm
//! Source lines 7238-7399 (insertion, median, partition and sort),
//! 5558-5571,5671-5719,5843-5853,6076-6081 (heap fallback).
//! Copyright (c) Microsoft Corporation.
//! SPDX-License-Identifier: Apache-2.0 WITH LLVM-exception
//! Modified into safe Rust; keys are immutable and only identities move.
/*
The Microsoft C++ Standard Library is under the Apache License v2.0 with LLVM Exception:

                                 Apache License
                           Version 2.0, January 2004
                        http://www.apache.org/licenses/

   TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION

   1. Definitions.

      "License" shall mean the terms and conditions for use, reproduction,
      and distribution as defined by Sections 1 through 9 of this document.

      "Licensor" shall mean the copyright owner or entity authorized by
      the copyright owner that is granting the License.

      "Legal Entity" shall mean the union of the acting entity and all
      other entities that control, are controlled by, or are under common
      control with that entity. For the purposes of this definition,
      "control" means (i) the power, direct or indirect, to cause the
      direction or management of such entity, whether by contract or
      otherwise, or (ii) ownership of fifty percent (50%) or more of the
      outstanding shares, or (iii) beneficial ownership of such entity.

      "You" (or "Your") shall mean an individual or Legal Entity
      exercising permissions granted by this License.

      "Source" form shall mean the preferred form for making modifications,
      including but not limited to software source code, documentation
      source, and configuration files.

      "Object" form shall mean any form resulting from mechanical
      transformation or translation of a Source form, including but
      not limited to compiled object code, generated documentation,
      and conversions to other media types.

      "Work" shall mean the work of authorship, whether in Source or
      Object form, made available under the License, as indicated by a
      copyright notice that is included in or attached to the work
      (an example is provided in the Appendix below).

      "Derivative Works" shall mean any work, whether in Source or Object
      form, that is based on (or derived from) the Work and for which the
      editorial revisions, annotations, elaborations, or other modifications
      represent, as a whole, an original work of authorship. For the purposes
      of this License, Derivative Works shall not include works that remain
      separable from, or merely link (or bind by name) to the interfaces of,
      the Work and Derivative Works thereof.

      "Contribution" shall mean any work of authorship, including
      the original version of the Work and any modifications or additions
      to that Work or Derivative Works thereof, that is intentionally
      submitted to Licensor for inclusion in the Work by the copyright owner
      or by an individual or Legal Entity authorized to submit on behalf of
      the copyright owner. For the purposes of this definition, "submitted"
      means any form of electronic, verbal, or written communication sent
      to the Licensor or its representatives, including but not limited to
      communication on electronic mailing lists, source code control systems,
      and issue tracking systems that are managed by, or on behalf of, the
      Licensor for the purpose of discussing and improving the Work, but
      excluding communication that is conspicuously marked or otherwise
      designated in writing by the copyright owner as "Not a Contribution."

      "Contributor" shall mean Licensor and any individual or Legal Entity
      on behalf of whom a Contribution has been received by Licensor and
      subsequently incorporated within the Work.

   2. Grant of Copyright License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      copyright license to reproduce, prepare Derivative Works of,
      publicly display, publicly perform, sublicense, and distribute the
      Work and such Derivative Works in Source or Object form.

   3. Grant of Patent License. Subject to the terms and conditions of
      this License, each Contributor hereby grants to You a perpetual,
      worldwide, non-exclusive, no-charge, royalty-free, irrevocable
      (except as stated in this section) patent license to make, have made,
      use, offer to sell, sell, import, and otherwise transfer the Work,
      where such license applies only to those patent claims licensable
      by such Contributor that are necessarily infringed by their
      Contribution(s) alone or by combination of their Contribution(s)
      with the Work to which such Contribution(s) was submitted. If You
      institute patent litigation against any entity (including a
      cross-claim or counterclaim in a lawsuit) alleging that the Work
      or a Contribution incorporated within the Work constitutes direct
      or contributory patent infringement, then any patent licenses
      granted to You under this License for that Work shall terminate
      as of the date such litigation is filed.

   4. Redistribution. You may reproduce and distribute copies of the
      Work or Derivative Works thereof in any medium, with or without
      modifications, and in Source or Object form, provided that You
      meet the following conditions:

      (a) You must give any other recipients of the Work or
          Derivative Works a copy of this License; and

      (b) You must cause any modified files to carry prominent notices
          stating that You changed the files; and

      (c) You must retain, in the Source form of any Derivative Works
          that You distribute, all copyright, patent, trademark, and
          attribution notices from the Source form of the Work,
          excluding those notices that do not pertain to any part of
          the Derivative Works; and

      (d) If the Work includes a "NOTICE" text file as part of its
          distribution, then any Derivative Works that You distribute must
          include a readable copy of the attribution notices contained
          within such NOTICE file, excluding those notices that do not
          pertain to any part of the Derivative Works, in at least one
          of the following places: within a NOTICE text file distributed
          as part of the Derivative Works; within the Source form or
          documentation, if provided along with the Derivative Works; or,
          within a display generated by the Derivative Works, if and
          wherever such third-party notices normally appear. The contents
          of the NOTICE file are for informational purposes only and
          do not modify the License. You may add Your own attribution
          notices within Derivative Works that You distribute, alongside
          or as an addendum to the NOTICE text from the Work, provided
          that such additional attribution notices cannot be construed
          as modifying the License.

      You may add Your own copyright statement to Your modifications and
      may provide additional or different license terms and conditions
      for use, reproduction, or distribution of Your modifications, or
      for any such Derivative Works as a whole, provided Your use,
      reproduction, and distribution of the Work otherwise complies with
      the conditions stated in this License.

   5. Submission of Contributions. Unless You explicitly state otherwise,
      any Contribution intentionally submitted for inclusion in the Work
      by You to the Licensor shall be under the terms and conditions of
      this License, without any additional terms or conditions.
      Notwithstanding the above, nothing herein shall supersede or modify
      the terms of any separate license agreement you may have executed
      with Licensor regarding such Contributions.

   6. Trademarks. This License does not grant permission to use the trade
      names, trademarks, service marks, or product names of the Licensor,
      except as required for reasonable and customary use in describing the
      origin of the Work and reproducing the content of the NOTICE file.

   7. Disclaimer of Warranty. Unless required by applicable law or
      agreed to in writing, Licensor provides the Work (and each
      Contributor provides its Contributions) on an "AS IS" BASIS,
      WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or
      implied, including, without limitation, any warranties or conditions
      of TITLE, NON-INFRINGEMENT, MERCHANTABILITY, or FITNESS FOR A
      PARTICULAR PURPOSE. You are solely responsible for determining the
      appropriateness of using or redistributing the Work and assume any
      risks associated with Your exercise of permissions under this License.

   8. Limitation of Liability. In no event and under no legal theory,
      whether in tort (including negligence), contract, or otherwise,
      unless required by applicable law (such as deliberate and grossly
      negligent acts) or agreed to in writing, shall any Contributor be
      liable to You for damages, including any direct, indirect, special,
      incidental, or consequential damages of any character arising as a
      result of this License or out of the use or inability to use the
      Work (including but not limited to damages for loss of goodwill,
      work stoppage, computer failure or malfunction, or any and all
      other commercial damages or losses), even if such Contributor
      has been advised of the possibility of such damages.

   9. Accepting Warranty or Additional Liability. While redistributing
      the Work or Derivative Works thereof, You may choose to offer,
      and charge a fee for, acceptance of support, warranty, indemnity,
      or other liability obligations and/or rights consistent with this
      License. However, in accepting such obligations, You may act only
      on Your own behalf and on Your sole responsibility, not on behalf
      of any other Contributor, and only if You agree to indemnify,
      defend, and hold each Contributor harmless for any liability
      incurred by, or claims asserted against, such Contributor by reason
      of your accepting any such warranty or additional liability.

   END OF TERMS AND CONDITIONS

   APPENDIX: How to apply the Apache License to your work.

      To apply the Apache License to your work, attach the following
      boilerplate notice, with the fields enclosed by brackets "[]"
      replaced with your own identifying information. (Don't include
      the brackets!)  The text should be enclosed in the appropriate
      comment syntax for the file format. We also recommend that a
      file or class name and description of purpose be included on the
      same "printed page" as the copyright notice for easier
      identification within third-party archives.

   Copyright [yyyy] [name of copyright owner]

   Licensed under the Apache License, Version 2.0 (the "License");
   you may not use this file except in compliance with the License.
   You may obtain a copy of the License at

       http://www.apache.org/licenses/LICENSE-2.0

   Unless required by applicable law or agreed to in writing, software
   distributed under the License is distributed on an "AS IS" BASIS,
   WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
   See the License for the specific language governing permissions and
   limitations under the License.

---- LLVM Exceptions to the Apache 2.0 License ----

As an exception, if, as a result of your compiling your source code, portions
of this Software are embedded into an Object form of such source code, you
may redistribute such embedded portions in such Object form without complying
with the conditions of Sections 4(a), 4(b) and 4(d) of the License.

In addition, if you combine or link compiled forms of this Software with
software that is licensed under the GPLv2 ("Combined Software") and if a
court of competent jurisdiction determines that the patent provision (Section
3), the indemnity provision (Section 9) or other Section of the License
conflicts with the conditions of the GPLv2, you may retroactively and
prospectively choose to deem waived or otherwise exclude such Section(s) of
the License, but only in their entirety and only with respect to the Combined
Software.

*/
use super::Cell;

fn less(values: &[Cell], a: usize, b: usize) -> bool {
    values[a].cmp(&values[b]).is_lt()
}

pub(super) fn sort(values: &[Cell], positions: &mut [usize]) {
    sort_with_budget(values, positions, positions.len());
}

fn sort_with_budget(values: &[Cell], mut positions: &mut [usize], mut budget: usize) {
    loop {
        if positions.len() <= 32 {
            for i in 1..positions.len() {
                let key = positions[i];
                let mut hole = i;
                while hole > 0 && less(values, key, positions[hole - 1]) {
                    positions[hole] = positions[hole - 1];
                    hole -= 1;
                }
                positions[hole] = key;
            }
            return;
        }
        if budget == 0 {
            heap_sort(values, positions);
            return;
        }
        let (first, last) = partition(values, positions);
        budget = (budget >> 1) + (budget >> 2);
        let (low, rest) = positions.split_at_mut(first);
        let (_, high) = rest.split_at_mut(last - first);
        if low.len() < high.len() {
            sort_with_budget(values, low, budget);
            positions = high;
        } else {
            sort_with_budget(values, high, budget);
            positions = low;
        }
    }
}

fn median(values: &[Cell], p: &mut [usize], first: usize, mid: usize, last: usize) {
    if less(values, p[mid], p[first]) {
        p.swap(mid, first);
    }
    if less(values, p[last], p[mid]) {
        p.swap(last, mid);
        if less(values, p[mid], p[first]) {
            p.swap(mid, first);
        }
    }
}

fn partition(values: &[Cell], p: &mut [usize]) -> (usize, usize) {
    let len = p.len();
    let mid = len / 2;
    let last = len - 1;
    if last > 40 {
        let step = len / 8;
        median(values, p, 0, step, 2 * step);
        median(values, p, mid - step, mid, mid + step);
        median(values, p, last - 2 * step, last - step, last);
        median(values, p, step, mid, last - step);
    } else {
        median(values, p, 0, mid, last);
    }
    let mut pfirst = mid;
    let mut plast = mid + 1;
    while pfirst > 0 && values[p[pfirst - 1]] == values[p[pfirst]] {
        pfirst -= 1;
    }
    while plast < len && values[p[plast]] == values[p[pfirst]] {
        plast += 1;
    }
    let mut gfirst = plast;
    let mut glast = pfirst;
    loop {
        while gfirst < len {
            if less(values, p[pfirst], p[gfirst]) {
                gfirst += 1;
                continue;
            }
            if less(values, p[gfirst], p[pfirst]) {
                break;
            }
            if plast != gfirst {
                p.swap(plast, gfirst);
            }
            plast += 1;
            gfirst += 1;
        }
        while glast > 0 {
            if less(values, p[glast - 1], p[pfirst]) {
                glast -= 1;
                continue;
            }
            if less(values, p[pfirst], p[glast - 1]) {
                break;
            }
            pfirst -= 1;
            if pfirst != glast - 1 {
                p.swap(pfirst, glast - 1);
            }
            glast -= 1;
        }
        if glast == 0 && gfirst == len {
            return (pfirst, plast);
        }
        if glast == 0 {
            if plast != gfirst {
                p.swap(pfirst, plast);
            }
            plast += 1;
            p.swap(pfirst, gfirst);
            pfirst += 1;
            gfirst += 1;
        } else if gfirst == len {
            glast -= 1;
            pfirst -= 1;
            if glast != pfirst {
                p.swap(glast, pfirst);
            }
            plast -= 1;
            p.swap(pfirst, plast);
        } else {
            glast -= 1;
            p.swap(gfirst, glast);
            gfirst += 1;
        }
    }
}

fn heap_sort(values: &[Cell], p: &mut [usize]) {
    for hole in (0..p.len() / 2).rev() {
        let key = p[hole];
        sift(values, p, hole, p.len(), key);
    }
    for end in (1..p.len()).rev() {
        let key = p[end];
        p[end] = p[0];
        sift(values, p, 0, end, key);
    }
}

fn sift(values: &[Cell], p: &mut [usize], mut hole: usize, bottom: usize, key: usize) {
    let top = hole;
    let mut index = hole;
    let last_parent = (bottom - 1) / 2;
    while index < last_parent {
        index = 2 * index + 2;
        if less(values, p[index], p[index - 1]) {
            index -= 1;
        }
        p[hole] = p[index];
        hole = index;
    }
    if index == last_parent && bottom.is_multiple_of(2) {
        p[hole] = p[bottom - 1];
        hole = bottom - 1;
    }
    while hole > top && less(values, p[(hole - 1) / 2], key) {
        p[hole] = p[(hole - 1) / 2];
        hole = (hole - 1) / 2;
    }
    p[hole] = key;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heap_fallback_matches_pinned_microsoft_source() {
        // Original C++ functions from the pinned algorithm header were
        // compiled and executed independently. These golden identity orders
        // exercise ties and odd/even heap sizes, without calling Rust sort.
        let cases: &[(usize, bool, &[usize])] = &[
            (
                33,
                false,
                &[
                    21, 28, 7, 14, 0, 12, 19, 26, 5, 17, 10, 24, 3, 31, 15, 8, 1, 22, 29, 20, 13,
                    27, 6, 32, 18, 4, 11, 25, 16, 9, 23, 2, 30,
                ],
            ),
            (
                33,
                true,
                &[
                    18, 22, 10, 16, 26, 8, 20, 4, 24, 12, 32, 28, 7, 17, 3, 19, 9, 21, 1, 23, 11,
                    25, 5, 27, 13, 31, 29, 15, 0, 2, 6, 14, 30,
                ],
            ),
            (
                34,
                false,
                &[
                    28, 21, 0, 7, 14, 33, 19, 26, 12, 5, 17, 31, 10, 3, 24, 15, 8, 1, 22, 29, 20,
                    13, 27, 6, 32, 18, 4, 11, 25, 16, 9, 23, 2, 30,
                ],
            ),
            (
                34,
                true,
                &[
                    18, 22, 10, 33, 26, 8, 20, 4, 24, 12, 32, 28, 16, 17, 3, 19, 9, 21, 1, 23, 11,
                    25, 5, 27, 13, 31, 29, 15, 7, 0, 2, 6, 14, 30,
                ],
            ),
            (
                65,
                false,
                &[
                    21, 7, 28, 56, 14, 49, 35, 63, 42, 0, 5, 33, 40, 19, 47, 12, 54, 61, 26, 59,
                    24, 17, 38, 45, 10, 3, 52, 31, 64, 15, 36, 8, 1, 43, 22, 50, 57, 29, 34, 20,
                    41, 27, 48, 55, 13, 6, 62, 32, 18, 39, 4, 46, 11, 25, 53, 60, 16, 37, 9, 44,
                    23, 51, 2, 58, 30,
                ],
            ),
            (
                65,
                true,
                &[
                    38, 46, 22, 34, 54, 18, 42, 10, 50, 26, 32, 58, 16, 36, 8, 40, 20, 44, 4, 48,
                    24, 52, 12, 56, 28, 64, 60, 15, 33, 7, 35, 17, 37, 3, 39, 19, 41, 9, 43, 21,
                    45, 1, 47, 23, 49, 11, 51, 25, 53, 5, 55, 27, 57, 13, 59, 29, 63, 61, 31, 0, 2,
                    6, 14, 30, 62,
                ],
            ),
            (
                129,
                false,
                &[
                    7, 56, 77, 42, 98, 63, 28, 70, 35, 91, 0, 105, 14, 126, 119, 49, 84, 112, 21,
                    68, 47, 19, 54, 82, 40, 89, 33, 75, 96, 5, 103, 110, 26, 12, 117, 61, 124, 66,
                    3, 94, 115, 38, 80, 87, 10, 17, 59, 101, 52, 122, 108, 31, 73, 24, 45, 127, 64,
                    15, 71, 36, 57, 8, 78, 85, 43, 92, 1, 22, 99, 50, 106, 113, 120, 29, 34, 69,
                    76, 41, 83, 20, 55, 90, 48, 97, 104, 111, 27, 13, 118, 6, 62, 125, 32, 67, 74,
                    18, 39, 81, 4, 88, 46, 95, 11, 102, 25, 53, 109, 116, 60, 123, 128, 65, 16, 72,
                    37, 79, 9, 86, 44, 93, 23, 100, 51, 107, 114, 58, 2, 121, 30,
                ],
            ),
            (
                129,
                true,
                &[
                    78, 94, 46, 70, 110, 38, 86, 22, 102, 54, 66, 118, 34, 74, 18, 82, 42, 90, 10,
                    98, 50, 106, 26, 114, 58, 64, 122, 32, 68, 16, 72, 36, 76, 8, 80, 40, 84, 20,
                    88, 44, 92, 4, 96, 48, 100, 24, 104, 52, 108, 12, 112, 56, 116, 28, 120, 60,
                    128, 124, 31, 65, 15, 67, 33, 69, 7, 71, 35, 73, 17, 75, 37, 77, 3, 79, 39, 81,
                    19, 83, 41, 85, 9, 87, 43, 89, 21, 91, 45, 93, 1, 95, 47, 97, 23, 99, 49, 101,
                    11, 103, 51, 105, 25, 107, 53, 109, 5, 111, 55, 113, 27, 115, 57, 117, 13, 119,
                    59, 121, 29, 123, 61, 127, 125, 63, 0, 2, 6, 14, 30, 62, 126,
                ],
            ),
        ];
        for &(n, equal, expected) in cases {
            let values = (0..n)
                .map(|i| Cell::Int(if equal { 0 } else { (i * 17 % 7) as i64 - 3 }))
                .collect::<Vec<_>>();
            let mut positions = (0..n).collect::<Vec<_>>();
            heap_sort(&values, &mut positions);
            tm_parity::ledger::check(
                "Microsoft STL 8eca13a3",
                "NumPy sort heap fallback",
                &format!("heap-{n}-equal-{equal}"),
                &tm_parity::compare_exact(&positions, expected),
                "Original Microsoft C++ source functions executed independently; exact identity order.",
            );
        }
    }
}
