# SPDX-License-Identifier: GPL-3.0-or-later
# What makes the editor a program of FavorOS: its look, its pages, its pictures for checking.
# The colour mathematics of the engine, shared with the small pictures of the nodes.
find_path(FAVOR_ENGINE favor-cut/grade.h REQUIRED)
set(kdenlive_SRCS
  ${kdenlive_SRCS}
    favor/favortheme.cpp
    favor/favorstyle.cpp
    favor/pagebar.cpp
    favor/strip.cpp
    favor/tiles.cpp
    favor/topbar.cpp
    favor/editing.cpp
    favor/pages.cpp
    favor/gradestack.cpp
    favor/palette.cpp
    favor/wheels.cpp
    favor/gradetools.cpp
    favor/nodegraph.cpp
    favor/inspector.cpp
    favor/filecard.cpp
    favor/cards.cpp
    favor/reframe.cpp
    favor/deliver.cpp
    favor/hardware.cpp
    favor/finder.cpp
    favor/meters.cpp
    favor/soundcurve.cpp
    favor/start.cpp
    favor/transport.cpp
    favor/titles.cpp
    favor/titlehandles.cpp
    favor/corner.cpp
    favor/tools.cpp
    favor/shots.cpp
  PARENT_SCOPE)
install(DIRECTORY ${CMAKE_CURRENT_LIST_DIR}/cards DESTINATION ${KDE_INSTALL_DATADIR}/favor-cut)
