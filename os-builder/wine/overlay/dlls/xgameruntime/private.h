/*
 * Xbox Game runtime Library
 *
 * Copyright 2026 Olivia Ryan
 *
 * This library is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 *
 * This library is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the GNU
 * Lesser General Public License for more details.
 *
 * You should have received a copy of the GNU Lesser General Public
 * License along with this library; if not, write to the Free Software
 * Foundation, Inc., 51 Franklin St, Fifth Floor, Boston, MA 02110-1301, USA
 */

#define COBJMACROS

#include <roapi.h>
#include <wine/debug.h>
#include <winstring.h>

#include <xaccessibility.h>
#include <xappcapture.h>
#include <xasync.h>
#include <xasyncprovider.h>
#include <xdisplay.h>
#include <xerror.h>
#include <xgame.h>
#include <xgameactivation.h>
#include <xgameerr.h>
#include <xgameevent.h>
#include <xgameinvite.h>
#include <xgameprotocol.h>
#include <xgameruntimefeature.h>
#include <xgameruntimetypes.h>
#include <xgamesave.h>
#include <xgamestreaming.h>
#include <xgameui.h>
#include <xnetworking.h>
#include <xpackage.h>
#include <xpersistentlocalstorage.h>
#include <xspeechsynthesizer.h>
#include <xstore.h>
#include <xsystem.h>
#include <xtaskqueue.h>
#include <xuser.h>

/* April 2026 Release of GDK */
#define GDKC_VERSION 10002L
#define GAMING_SERVICES_VERSION 7822L

#define WIDL_using_Windows_Foundation
#define WIDL_using_Windows_Foundation_Collections
#include <windows.foundation.h>
#define WIDL_using_Windows_Globalization
#include <windows.globalization.h>
#define WIDL_using_Windows_System_Profile
#include <windows.system.profile.h>

/* xodus.c */
HRESULT xodus_request( UINT32 type, const char *request, char **response );
char   *xml_tag( const char *xml, const char *tag );
char   *xml_escape( const char *str );
char   *game_config_value( const char *tag );
UINT32  game_title_id(void);

/* xasync.c */
HRESULT x_task_queue_submit( XTaskQueueHandle queue, XTaskQueuePort port, UINT32 delay_ms, void *context, XTaskQueueCallback *callback );
HRESULT x_task_queue_create( XTaskQueueDispatchMode work_mode, XTaskQueueDispatchMode completion_mode, XTaskQueueHandle *queue );
HRESULT x_task_queue_create_composite( XTaskQueuePortHandle work, XTaskQueuePortHandle completion, XTaskQueueHandle *queue );
HRESULT x_task_queue_get_port( XTaskQueueHandle queue, XTaskQueuePort port, XTaskQueuePortHandle *handle );
HRESULT x_task_queue_duplicate( XTaskQueueHandle queue, XTaskQueueHandle *duplicated );
void    x_task_queue_close( XTaskQueueHandle queue );
BOOLEAN x_task_queue_dispatch( XTaskQueueHandle queue, XTaskQueuePort port, UINT32 timeout_ms );
HRESULT x_task_queue_register_waiter( XTaskQueueHandle queue, XTaskQueuePort port, HANDLE handle, void *context, XTaskQueueCallback *callback, XTaskQueueRegistrationToken *token );
void    x_task_queue_unregister_waiter( XTaskQueueHandle queue, XTaskQueueRegistrationToken token );
HRESULT x_task_queue_register_monitor( XTaskQueueHandle queue, void *context, XTaskQueueMonitorCallback *callback, XTaskQueueRegistrationToken *token );
void    x_task_queue_unregister_monitor( XTaskQueueHandle queue, XTaskQueueRegistrationToken token );
HRESULT x_task_queue_terminate( XTaskQueueHandle queue, BOOLEAN wait, void *context, XTaskQueueTerminatedCallback *callback );
BOOLEAN x_task_queue_get_process_queue( XTaskQueueHandle *queue );
void    x_task_queue_set_process_queue( XTaskQueueHandle queue );
HRESULT x_async_begin( XAsyncBlock *block, void *context, const void *identity, const char *name, XAsyncProvider *provider );
HRESULT x_async_schedule( XAsyncBlock *block, UINT32 delay_ms );
void    x_async_complete( XAsyncBlock *block, HRESULT result, SIZE_T needed );
HRESULT x_async_get_status( XAsyncBlock *block, BOOLEAN wait );
HRESULT x_async_get_result_size( XAsyncBlock *block, SIZE_T *size );
HRESULT x_async_get_result( XAsyncBlock *block, const void *identity, SIZE_T size, void *buffer, SIZE_T *used );
void    x_async_cancel( XAsyncBlock *block );
HRESULT x_async_run( XAsyncBlock *block, XAsyncWork *work );

extern DWORD tlsIndex;

extern IXAccessibilityImpl *x_accessibility_impl;
extern IXAppCaptureImpl *x_app_capture_impl;
extern IXAppCaptureMetadataImpl *x_app_capture_metadata_impl;
extern IXDisplayImpl *x_display_impl;
extern IXErrorImpl *x_error_impl;
extern IXGameImpl *x_game_impl;
extern IXGameActivationImpl *x_game_activation_impl;
extern IXGameEventImpl *x_game_event_impl;
extern IXGameInviteImpl *x_game_invite_impl;
extern IXGameProtocolImpl *x_game_protocol_impl;
extern IXGameRuntimeFeatureImpl *x_game_runtime_feature_impl;
extern IXGameSaveImpl *x_game_save_impl;
extern IXGameStreamingImpl *x_game_streaming_impl;
extern IXGameUiImpl *x_game_ui_impl;
extern IXLauncherImpl *x_launcher_impl;
extern IXNetworkingImpl *x_networking_impl;
extern IXPackageImpl *x_package_impl;
extern IXPersistentLocalStorageImpl *x_persistent_local_storage_impl;
extern IXStoreImpl *x_store_impl;
extern IXSystemImpl *x_system_impl;
extern IXSystemAnalyticsImpl *x_system_analytics_impl;
extern IXThreadingImpl *x_threading_impl;
extern IXUserImpl *x_user_impl;
extern IXUserDeviceImpl *x_user_device_impl;

HRESULT WINAPI QueryApiImpl( const GUID *classId, REFIID interfaceId, void **out );
