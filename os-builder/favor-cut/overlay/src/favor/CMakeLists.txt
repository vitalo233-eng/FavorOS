# SPDX-License-Identifier: GPL-3.0-or-later
# What makes the editor a program of FavorOS: its look, its pages, its pictures for checking.
set(kdenlive_SRCS
  ${kdenlive_SRCS}
    favor/favortheme.cpp
    favor/favorstyle.cpp
    favor/pagebar.cpp
    favor/topbar.cpp
    favor/pages.cpp
    favor/wheels.cpp
    favor/inspector.cpp
    favor/deliver.cpp
    favor/hardware.cpp
    favor/shots.cpp
  PARENT_SCOPE)
