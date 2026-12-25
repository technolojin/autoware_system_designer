# Copyright 2026 TIER IV, inc.
#
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# awsd, the builder the macros of this package run.
#   autoware_system_designer_AWSD_EXECUTABLE  the binary
#   autoware_system_designer_AWSD_TARGET      the target that builds it; set only in the build tree of
#                                             autoware_system_designer, where the binary is not installed yet
macro(autoware_system_designer_find_awsd)
  # Derived again from the package directory when a function scope around find_package dropped the variable.
  if(NOT autoware_system_designer_AWSD_EXECUTABLE)
    get_filename_component(autoware_system_designer_AWSD_EXECUTABLE
      "${autoware_system_designer_DIR}/../../../lib/autoware_system_designer/awsd" ABSOLUTE)
  endif()
endmacro()
