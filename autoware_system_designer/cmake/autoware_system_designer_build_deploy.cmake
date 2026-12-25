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

macro(autoware_system_designer_build_deploy project_name)
  # Supported invocation patterns:
  #   autoware_system_designer_build_deploy(<project> <deployment_name>.deployments)
  #   autoware_system_designer_build_deploy(<project> <design_file>)
  #   autoware_system_designer_build_deploy(<project> <name>.subsystem)
  #   autoware_system_designer_build_deploy(<project> <deployment_or_system_target> PRINT_LEVEL=<LEVEL>)
  #   autoware_system_designer_build_deploy(<project> <deployment_or_system_target> STRICT=<AUTO|ON|OFF>)
  #   autoware_system_designer_build_deploy(<project> <deployment_or_system_target> PRINT_LEVEL=<LEVEL> STRICT=<AUTO|ON|OFF>)
  # PRINT_LEVEL controls what is printed to the terminal (stderr).
  # STRICT controls whether deployment generation failure fails the build.
  #   AUTO: follow AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT (default)
  #   ON:   fail build when deployment generation fails
  #   OFF:  warn and continue local build
  # A subsystem target reads <name>.subsystem.yaml under design/ and writes its entry launch file to
  # share/<project>/launch/<name>.launch.xml and its parameter files to share/<project>/exports/<name>/config/.
  # Full logs are still written to the per-target log file.
  # Valid levels: DEBUG, INFO, WARNING, ERROR, CRITICAL.
  set(_EXTRA_ARGS ${ARGN})
  list(LENGTH _EXTRA_ARGS _EXTRA_LEN)
  if(_EXTRA_LEN LESS 1)
    message(FATAL_ERROR "autoware_system_designer_build_deploy: expected at least 1 extra arg (<deployment|design>), got ${_EXTRA_LEN}: ${_EXTRA_ARGS}")
  endif()
  list(GET _EXTRA_ARGS 0 _INPUT_NAME)

  # Defaults
  set(_PRINT_LEVEL "ERROR")
  set(_STRICT_MODE "AUTO")

  # Parse optional args: PRINT_LEVEL=<LEVEL>, STRICT=<AUTO|ON|OFF>
  if(_EXTRA_LEN GREATER 1)
    math(EXPR _LAST_IDX "${_EXTRA_LEN} - 1")
    foreach(_IDX RANGE 1 ${_LAST_IDX})
      list(GET _EXTRA_ARGS ${_IDX} _OPT)
      if(_OPT MATCHES "^PRINT_LEVEL=.+$")
        string(REPLACE "=" ";" _PAIR "${_OPT}")
        list(GET _PAIR 1 _PRINT_LEVEL)
      elseif(_OPT MATCHES "^STRICT=.+$")
        string(REPLACE "=" ";" _PAIR "${_OPT}")
        list(GET _PAIR 1 _STRICT_MODE)
        string(TOUPPER "${_STRICT_MODE}" _STRICT_MODE)
        if(NOT _STRICT_MODE STREQUAL "AUTO" AND NOT _STRICT_MODE STREQUAL "ON" AND NOT _STRICT_MODE STREQUAL "OFF")
          message(FATAL_ERROR "autoware_system_designer_build_deploy: STRICT must be AUTO, ON, or OFF. Got: ${_OPT}")
        endif()
      else()
        message(FATAL_ERROR "autoware_system_designer_build_deploy: supported optional args are PRINT_LEVEL=<LEVEL> and STRICT=<AUTO|ON|OFF>. Got: ${_OPT}")
      endif()
    endforeach()
  endif()

  autoware_system_designer_find_awsd()

  set(OUTPUT_ROOT_DIR "${CMAKE_INSTALL_PREFIX}/share/${CMAKE_PROJECT_NAME}/")
  get_filename_component(WORKSPACE_ROOT "${CMAKE_BINARY_DIR}/../.." ABSOLUTE)

  # Workspace design manifests, collected into this package's build tree on every build so the
  # deployment sees the current set of design files without rebuilding autoware_system_designer.
  set(SYSTEM_DESIGNER_RESOURCE_DIR "${CMAKE_BINARY_DIR}/system_designer_resource")
  # Anchor that manifest paths are written relative to; defaults to the colcon workspace root.
  set(SYSTEM_DESIGN_MANIFEST_ANCHOR "" CACHE PATH
    "Workspace root recorded as the anchor for relative design manifest paths")
  if(SYSTEM_DESIGN_MANIFEST_ANCHOR)
    set(_MANIFEST_ANCHOR "${SYSTEM_DESIGN_MANIFEST_ANCHOR}")
  else()
    set(_MANIFEST_ANCHOR "${WORKSPACE_ROOT}")
  endif()
  # Installed packages outside the scan scope (package, its workspace layer, src) are mapped only on request.
  set(AUTOWARE_SYSTEM_DESIGNER_INCLUDE_INSTALLED_PACKAGES OFF CACHE BOOL
    "Map installed packages outside the system designer scan scope through the ament index")
  set(_COLLECT_EXTRA_ARGS "")
  if(AUTOWARE_SYSTEM_DESIGNER_INCLUDE_INSTALLED_PACKAGES)
    list(APPEND _COLLECT_EXTRA_ARGS --include-installed)
  endif()
  set(LOG_DIR "${WORKSPACE_ROOT}/log/latest_build/${CMAKE_PROJECT_NAME}")
  set(LOG_FILE "${LOG_DIR}/build_${_INPUT_NAME}.log")
  # If OFF (default), deployment failures are reported but do not fail package build.
  # If ON, deployment failures fail package build (recommended for CI).
  if(NOT DEFINED AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT)
    set(AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT OFF)
  endif()
  string(TOLOWER "${_STRICT_MODE}" _STRICT_MODE_CLI)
  set(_WORKSPACE_ARGS "")
  if(EXISTS "${CMAKE_SOURCE_DIR}/workspace.yaml")
    list(APPEND _WORKSPACE_ARGS "${CMAKE_SOURCE_DIR}/workspace.yaml")
  endif()

  if(_INPUT_NAME MATCHES ".*\\.deployments$")
    # Deployments table name (without .yaml): resolve under this package's deployment directory.
    set(_DEPLOYMENT_FILE "${CMAKE_SOURCE_DIR}/deployment/${_INPUT_NAME}.yaml")
    set(_LOG_DESC "(deployments_table=${_INPUT_NAME})")
  elseif(_INPUT_NAME MATCHES ".*\\.system$")
    # Explicit system entity target.
    set(_DEPLOYMENT_FILE "${_INPUT_NAME}")
    set(_LOG_DESC "(system=${_INPUT_NAME})")
  elseif(_INPUT_NAME MATCHES "^([a-z][a-z0-9_]*)\\.subsystem$")
    # Subsystem: one entity behind the launch file it generates.
    set(_SUBSYSTEM_NAME "${CMAKE_MATCH_1}")
    file(GLOB_RECURSE _SUBSYSTEM_FILES "${CMAKE_SOURCE_DIR}/design/*${_INPUT_NAME}.yaml")
    list(FILTER _SUBSYSTEM_FILES INCLUDE REGEX "/${_SUBSYSTEM_NAME}\\.subsystem\\.yaml$")
    list(LENGTH _SUBSYSTEM_FILES _SUBSYSTEM_FILE_COUNT)
    if(NOT _SUBSYSTEM_FILE_COUNT EQUAL 1)
      message(FATAL_ERROR
        "autoware_system_designer_build_deploy: expected one ${_INPUT_NAME}.yaml under ${CMAKE_SOURCE_DIR}/design, "
        "found ${_SUBSYSTEM_FILE_COUNT}: ${_SUBSYSTEM_FILES}"
      )
    endif()
    list(GET _SUBSYSTEM_FILES 0 _DEPLOYMENT_FILE)
    set(_SUBSYSTEM_OUTPUT "launch/${_SUBSYSTEM_NAME}.launch.xml")
    # A source file or directory at a generated path would be installed over the generated one.
    foreach(_SUBSYSTEM_GENERATED "${_SUBSYSTEM_OUTPUT}" "exports/${_SUBSYSTEM_NAME}")
      if(EXISTS "${CMAKE_SOURCE_DIR}/${_SUBSYSTEM_GENERATED}")
        message(FATAL_ERROR
          "autoware_system_designer_build_deploy: ${_SUBSYSTEM_GENERATED} exists in the package source and would be "
          "installed over the generated subsystem files; remove it."
        )
      endif()
    endforeach()
    set(_LOG_DESC "(subsystem=${_INPUT_NAME}, output=${_SUBSYSTEM_OUTPUT})")
  else()
    message(FATAL_ERROR
      "autoware_system_designer_build_deploy: unsupported target '${_INPUT_NAME}'. "
      "Use '<name>.deployments', '<name>.subsystem' or '*.system'."
    )
  endif()

  # The manifest tree is shared by every deploy target of the package and collected once per build.
  set(_COLLECT_TARGET collect_system_design_manifests_${project_name})
  if(NOT TARGET ${_COLLECT_TARGET})
    add_custom_target(${_COLLECT_TARGET} ALL
      COMMAND ${CMAKE_COMMAND} -E make_directory ${LOG_DIR}
      COMMAND ${CMAKE_COMMAND} -E rm -rf ${SYSTEM_DESIGNER_RESOURCE_DIR}
      COMMAND ${autoware_system_designer_AWSD_EXECUTABLE} collect
        ${CMAKE_SOURCE_DIR}
        ${SYSTEM_DESIGNER_RESOURCE_DIR}
        ${CMAKE_INSTALL_PREFIX}
        --anchor ${_MANIFEST_ANCHOR}
        --workspace-root ${WORKSPACE_ROOT}
        ${_COLLECT_EXTRA_ARGS}
        --log-file ${LOG_DIR}/collect_system_design_manifests.log
      COMMENT "Collecting system design manifests; full log: ${LOG_DIR}/collect_system_design_manifests.log"
    )
    # An installed awsd needs no ordering; the one of this build tree has to be built first.
    if(autoware_system_designer_AWSD_TARGET)
      add_dependencies(${_COLLECT_TARGET} ${autoware_system_designer_AWSD_TARGET})
    endif()
  endif()

  add_custom_target(run_build_py_${_INPUT_NAME} ALL
    COMMAND ${CMAKE_COMMAND} -E env
      AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT=${AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT}
      ${autoware_system_designer_AWSD_EXECUTABLE} deploy
        --log-file ${LOG_FILE}
        --print-level ${_PRINT_LEVEL}
        --strict ${_STRICT_MODE_CLI}
        --package ${CMAKE_PROJECT_NAME}
        ${_DEPLOYMENT_FILE}
        ${SYSTEM_DESIGNER_RESOURCE_DIR}
        ${OUTPUT_ROOT_DIR}
        ${_WORKSPACE_ARGS}
    COMMENT "Running awsd deploy ${_LOG_DESC}. PRINT_LEVEL=${_PRINT_LEVEL}, STRICT=${_STRICT_MODE} (env default=${AUTOWARE_SYSTEM_DESIGNER_BUILD_DEPLOY_STRICT}); full log: ${LOG_FILE}"
  )
  add_dependencies(run_build_py_${_INPUT_NAME} ${_COLLECT_TARGET})
  autoware_system_designer_generated_param_files_target(_GENERATED_PARAM_FILES_TARGET)
  add_dependencies(run_build_py_${_INPUT_NAME} ${_GENERATED_PARAM_FILES_TARGET})
  add_dependencies(${project_name} run_build_py_${_INPUT_NAME})
endmacro()
