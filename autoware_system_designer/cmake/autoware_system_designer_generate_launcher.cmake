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

macro(autoware_system_designer_generate_launcher)
  # Check if design directory exists
  set(DESIGN_DIR "${CMAKE_CURRENT_SOURCE_DIR}/design")

  if(EXISTS ${DESIGN_DIR})
    autoware_system_designer_find_awsd()
    set(LAUNCHER_FILE_DIR "${CMAKE_INSTALL_PREFIX}/share/${PROJECT_NAME}/launcher/")

    # Set up logging
    get_filename_component(WORKSPACE_ROOT "${CMAKE_BINARY_DIR}/../.." ABSOLUTE)
    set(LOG_DIR "${WORKSPACE_ROOT}/log/latest_build/${PROJECT_NAME}")
    set(LOG_FILE "${LOG_DIR}/launcher_generation.log")

    # Find all node YAML files recursively
    file(GLOB_RECURSE NODE_YAML_FILES "${DESIGN_DIR}/*.node.yaml")

    if(NODE_YAML_FILES)
      message(STATUS "Found node YAML files in ${PROJECT_NAME}: ${NODE_YAML_FILES}")

      # One process generates every launcher of the package. The stamp lives beside the
      # launchers, so removing the install tree regenerates them.
      set(LAUNCHER_STAMP "${LAUNCHER_FILE_DIR}/.launcher_generation.stamp")
      add_custom_command(
        OUTPUT ${LAUNCHER_STAMP}
        COMMAND ${CMAKE_COMMAND} -E make_directory ${LAUNCHER_FILE_DIR}
        COMMAND ${CMAKE_COMMAND} -E make_directory ${LOG_DIR}
        COMMAND ${autoware_system_designer_AWSD_EXECUTABLE} node-launcher
          ${NODE_YAML_FILES} ${LAUNCHER_FILE_DIR} --workspace-root ${WORKSPACE_ROOT} --log-file ${LOG_FILE}
        COMMAND ${CMAKE_COMMAND} -E touch ${LAUNCHER_STAMP}
        DEPENDS ${NODE_YAML_FILES}
          ${autoware_system_designer_AWSD_EXECUTABLE} ${autoware_system_designer_AWSD_TARGET}
        COMMENT "Generating node launcher files of ${PROJECT_NAME}. Terminal shows warnings/errors; full log: ${LOG_FILE}"
        VERBATIM
      )

      # Create custom target for all launcher generation
      add_custom_target(${PROJECT_NAME}_generate_launcher ALL
        DEPENDS ${LAUNCHER_STAMP}
      )

      # Make sure the launcher generation runs before the main project target
      if(TARGET ${PROJECT_NAME})
        add_dependencies(${PROJECT_NAME} ${PROJECT_NAME}_generate_launcher)
      endif()

      # Install generated launcher files
      install(DIRECTORY ${LAUNCHER_FILE_DIR}/
        DESTINATION share/${PROJECT_NAME}/launcher
        FILES_MATCHING PATTERN "*.launch.xml"
      )

    else()
      message(STATUS "No node YAML files found for ${PROJECT_NAME} in ${DESIGN_DIR}")
    endif()

  else()
    message(STATUS "No design directory found at ${DESIGN_DIR}")
  endif()

endmacro()
