/*
 * FavorOS: kernel services KMDF (wdf01000.sys) and modern WDM drivers use that Wine's
 * ntoskrnl lacks — the runtime power framework (PoFx), high-resolution Ex timers, IRP activity
 * ids, remove-lock and MDL helpers. Windows drivers run in user space here (winedevice.exe)
 * and only drive USB devices handed to them through libusb, so there is no device power to
 * manage: components stay active (F0) and the device stays powered (D0); the drivers get the
 * callbacks they wait for, in the order Windows sends them.
 *
 * Copyright 2026 FavorOS
 *
 * This library is free software; you can redistribute it and/or modify it under the terms of
 * the GNU Lesser General Public License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#include <stdarg.h>
#include "ntoskrnl_private.h"
#include "ddk/ntddk.h"
#include "ddk/wdm.h"
#include "wine/debug.h"

WINE_DEFAULT_DEBUG_CHANNEL(ntoskrnl);

NTSTATUS WINAPI IoUnregisterPlugPlayNotification( void *entry );

/* ---------- Runtime power framework (PoFx) ---------- */

typedef void (WINAPI *PO_FX_COMPONENT_CALLBACK)( void *context, ULONG component );
typedef void (WINAPI *PO_FX_COMPONENT_STATE_CALLBACK)( void *context, ULONG component, ULONG state );
typedef void (WINAPI *PO_FX_DEVICE_CALLBACK)( void *context );
typedef NTSTATUS (WINAPI *PO_FX_POWER_CONTROL_CALLBACK)( void *context, const GUID *code, void *in,
                                                         SIZE_T in_size, void *out, SIZE_T out_size,
                                                         SIZE_T *returned );

typedef struct
{
    ULONGLONG TransitionLatency;
    ULONGLONG ResidencyRequirement;
    ULONG NominalPower;
} PO_FX_COMPONENT_IDLE_STATE;

typedef struct
{
    GUID Id;
    ULONG IdleStateCount;
    ULONG DeepestWakeableIdleState;
    PO_FX_COMPONENT_IDLE_STATE *IdleStates;
} PO_FX_COMPONENT_V1;

typedef struct
{
    ULONG Version;
    ULONG ComponentCount;
    PO_FX_COMPONENT_CALLBACK ComponentActiveConditionCallback;
    PO_FX_COMPONENT_CALLBACK ComponentIdleConditionCallback;
    PO_FX_COMPONENT_STATE_CALLBACK ComponentIdleStateCallback;
    PO_FX_DEVICE_CALLBACK DevicePowerRequiredCallback;
    PO_FX_DEVICE_CALLBACK DevicePowerNotRequiredCallback;
    PO_FX_POWER_CONTROL_CALLBACK PowerControlCallback;
    void *DeviceContext;
    PO_FX_COMPONENT_V1 Components[1];
} PO_FX_DEVICE_V1;

#define PO_FX_FLAG_BLOCKING 0x1
#define PO_FX_FLAG_ASYNC_ONLY 0x2

struct pofx_device
{
    DEVICE_OBJECT *pdo;
    PO_FX_DEVICE_V1 callbacks;     /* copied header (components not needed) */
    ULONG component_count;
    LONG *active_refs;             /* per component activation references */
    BOOL started;
};

static void pofx_active( struct pofx_device *dev, ULONG component )
{
    if (dev->callbacks.ComponentActiveConditionCallback)
        dev->callbacks.ComponentActiveConditionCallback( dev->callbacks.DeviceContext, component );
}

/***********************************************************************
 *           PoFxRegisterDevice   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI PoFxRegisterDevice( DEVICE_OBJECT *pdo, PO_FX_DEVICE_V1 *device, void **handle )
{
    struct pofx_device *dev;

    TRACE( "pdo %p, device %p, version %lu, components %lu.\n", pdo, device,
           device ? device->Version : 0, device ? device->ComponentCount : 0 );
    if (!device || !handle || !device->ComponentCount) return STATUS_INVALID_PARAMETER;
    if (!(dev = calloc( 1, sizeof(*dev) ))) return STATUS_INSUFFICIENT_RESOURCES;
    if (!(dev->active_refs = calloc( device->ComponentCount, sizeof(LONG) )))
    {
        free( dev );
        return STATUS_INSUFFICIENT_RESOURCES;
    }
    dev->pdo = pdo;
    dev->callbacks = *device;
    dev->component_count = device->ComponentCount;
    *handle = dev;
    return STATUS_SUCCESS;
}

/***********************************************************************
 *           PoFxUnregisterDevice   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxUnregisterDevice( void *handle )
{
    struct pofx_device *dev = handle;

    TRACE( "handle %p.\n", handle );
    if (!dev) return;
    free( dev->active_refs );
    free( dev );
}

/***********************************************************************
 *           PoFxStartDevicePowerManagement   (NTOSKRNL.EXE.@)
 *
 * Components start active (F0) and the device powered (D0); nothing is ever powered down.
 */
void WINAPI PoFxStartDevicePowerManagement( void *handle )
{
    struct pofx_device *dev = handle;

    TRACE( "handle %p.\n", handle );
    if (dev) dev->started = TRUE;
}

/***********************************************************************
 *           PoFxActivateComponent   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxActivateComponent( void *handle, ULONG component, ULONG flags )
{
    struct pofx_device *dev = handle;

    TRACE( "handle %p, component %lu, flags %#lx.\n", handle, component, flags );
    if (!dev || component >= dev->component_count) return;
    /* First reference: the component becomes active — it already is (F0), say so at once. */
    if (InterlockedIncrement( &dev->active_refs[component] ) == 1) pofx_active( dev, component );
}

/***********************************************************************
 *           PoFxIdleComponent   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxIdleComponent( void *handle, ULONG component, ULONG flags )
{
    struct pofx_device *dev = handle;

    TRACE( "handle %p, component %lu, flags %#lx.\n", handle, component, flags );
    if (!dev || component >= dev->component_count) return;
    if (InterlockedDecrement( &dev->active_refs[component] ) <= 0)
    {
        dev->active_refs[component] = 0;
        if (dev->callbacks.ComponentIdleConditionCallback)
            dev->callbacks.ComponentIdleConditionCallback( dev->callbacks.DeviceContext, component );
    }
}

/***********************************************************************
 *           PoFxCompleteIdleCondition   (NTOSKRNL.EXE.@)
 *
 * The component may now go idle; it stays in F0 (no idle-state transition is requested).
 */
void WINAPI PoFxCompleteIdleCondition( void *handle, ULONG component )
{
    TRACE( "handle %p, component %lu.\n", handle, component );
}

/***********************************************************************
 *           PoFxCompleteIdleState   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxCompleteIdleState( void *handle, ULONG component )
{
    TRACE( "handle %p, component %lu.\n", handle, component );
}

/***********************************************************************
 *           PoFxCompleteDevicePowerNotRequired   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxCompleteDevicePowerNotRequired( void *handle )
{
    TRACE( "handle %p.\n", handle );
}

/***********************************************************************
 *           PoFxReportDevicePoweredOn   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxReportDevicePoweredOn( void *handle )
{
    TRACE( "handle %p.\n", handle );
}

/***********************************************************************
 *           PoFxSetDeviceIdleTimeout   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxSetDeviceIdleTimeout( void *handle, ULONGLONG timeout )
{
    TRACE( "handle %p, timeout %s.\n", handle, wine_dbgstr_longlong(timeout) );
}

/***********************************************************************
 *           PoFxSetComponentLatency   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxSetComponentLatency( void *handle, ULONG component, ULONGLONG latency )
{
    TRACE( "handle %p, component %lu.\n", handle, component );
}

/***********************************************************************
 *           PoFxSetComponentResidency   (NTOSKRNL.EXE.@)
 */
void WINAPI PoFxSetComponentResidency( void *handle, ULONG component, ULONGLONG residency )
{
    TRACE( "handle %p, component %lu.\n", handle, component );
}

/***********************************************************************
 *           PoFxPowerControl   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI PoFxPowerControl( void *handle, const GUID *code, void *in, SIZE_T in_size,
                                  void *out, SIZE_T out_size, SIZE_T *returned )
{
    TRACE( "handle %p, code %s.\n", handle, debugstr_guid(code) );
    if (returned) *returned = 0;
    return STATUS_NOT_SUPPORTED;
}

/***********************************************************************
 *           PoGetSystemWake   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI PoGetSystemWake( IRP *irp )
{
    return FALSE;
}

/***********************************************************************
 *           PoSetSystemWake   (NTOSKRNL.EXE.@)
 */
void WINAPI PoSetSystemWake( IRP *irp )
{
}

/* ---------- High-resolution Ex timers (Windows 8.1+) ---------- */

typedef void (WINAPI *EXT_CALLBACK)( void *timer, void *context );
typedef void (WINAPI *EXT_DELETE_CALLBACK)( void *context );

typedef struct
{
    ULONG Version;
    ULONG Reserved;
    EXT_DELETE_CALLBACK DeleteCallback;
    void *DeleteContext;
} EXT_DELETE_PARAMETERS;

struct ex_timer
{
    KTIMER timer;
    KDPC dpc;
    EXT_CALLBACK callback;
    void *context;
};

static void WINAPI ex_timer_dpc( KDPC *dpc, void *context, void *arg1, void *arg2 )
{
    struct ex_timer *t = context;
    if (t->callback) t->callback( t, t->context );
}

/***********************************************************************
 *           ExAllocateTimer   (NTOSKRNL.EXE.@)
 */
void * WINAPI ExAllocateTimer( EXT_CALLBACK callback, void *context, ULONG attributes )
{
    struct ex_timer *t;

    TRACE( "callback %p, context %p, attributes %#lx.\n", callback, context, attributes );
    if (!(t = calloc( 1, sizeof(*t) ))) return NULL;
    t->callback = callback;
    t->context = context;
    KeInitializeTimerEx( &t->timer, NotificationTimer );
    KeInitializeDpc( &t->dpc, ex_timer_dpc, t );
    return t;
}

/***********************************************************************
 *           ExSetTimer   (NTOSKRNL.EXE.@)
 *
 * DueTime: negative = relative, positive = absolute (100 ns units); Period in 100 ns units.
 */
BOOLEAN WINAPI ExSetTimer( void *timer, LONGLONG due_time, LONGLONG period, void *parameters )
{
    struct ex_timer *t = timer;
    LARGE_INTEGER due;
    LONG period_ms = period > 0 ? (LONG)max( 1, period / 10000 ) : 0;

    TRACE( "timer %p, due %s, period %s.\n", timer, wine_dbgstr_longlong(due_time), wine_dbgstr_longlong(period) );
    if (!t) return FALSE;
    due.QuadPart = due_time;
    return KeSetTimerEx( &t->timer, due, period_ms, &t->dpc );
}

/***********************************************************************
 *           ExCancelTimer   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI ExCancelTimer( void *timer, void *parameters )
{
    struct ex_timer *t = timer;

    TRACE( "timer %p.\n", timer );
    return t ? KeCancelTimer( &t->timer ) : FALSE;
}

/***********************************************************************
 *           ExDeleteTimer   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI ExDeleteTimer( void *timer, BOOLEAN cancel, BOOLEAN wait, EXT_DELETE_PARAMETERS *parameters )
{
    struct ex_timer *t = timer;
    BOOLEAN was_set;

    TRACE( "timer %p, cancel %u, wait %u.\n", timer, cancel, wait );
    if (!t) return FALSE;
    /* KeCancelTimer also waits for a running callback. */
    was_set = KeCancelTimer( &t->timer );
    if (parameters && parameters->DeleteCallback) parameters->DeleteCallback( parameters->DeleteContext );
    free( t );
    return was_set;
}

/***********************************************************************
 *           KeSetCoalescableTimer   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI KeSetCoalescableTimer( KTIMER *timer, LARGE_INTEGER due_time, ULONG period,
                                      ULONG tolerable_delay, KDPC *dpc )
{
    return KeSetTimerEx( timer, due_time, period, dpc );
}

/* ---------- IRP activity ids, ETW, WMI ---------- */

/***********************************************************************
 *           IoGetActivityIdIrp   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI IoGetActivityIdIrp( IRP *irp, GUID *guid )
{
    if (guid) memset( guid, 0, sizeof(*guid) );
    return STATUS_NOT_FOUND;
}

/***********************************************************************
 *           IoSetActivityIdIrp   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI IoSetActivityIdIrp( IRP *irp, const GUID *guid )
{
    return STATUS_SUCCESS;
}

/***********************************************************************
 *           EtwActivityIdControl   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI EtwActivityIdControl( ULONG code, GUID *activity_id )
{
    if (activity_id && code == 1 /* EVENT_ACTIVITY_CTRL_GET_ID */) memset( activity_id, 0, sizeof(*activity_id) );
    return STATUS_SUCCESS;
}

/***********************************************************************
 *           IoWMIDeviceObjectToProviderId   (NTOSKRNL.EXE.@)
 */
ULONG WINAPI IoWMIDeviceObjectToProviderId( DEVICE_OBJECT *device )
{
    return (ULONG)(ULONG_PTR)device;
}

/***********************************************************************
 *           IoWMIWriteEvent   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI IoWMIWriteEvent( void *event )
{
    ExFreePool( event );
    return STATUS_SUCCESS;
}

/***********************************************************************
 *           WmiQueryTraceInformation   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI WmiQueryTraceInformation( ULONG info_class, void *info, ULONG length,
                                          ULONG *required, void *buffer )
{
    if (required) *required = 0;
    return STATUS_NOT_SUPPORTED;
}

/***********************************************************************
 *           WmiTraceMessageVa   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI WmiTraceMessageVa( ULONG64 logger, ULONG flags, const GUID *guid, USHORT number,
                                   va_list args )
{
    return STATUS_SUCCESS;
}

/***********************************************************************
 *           IoWriteErrorLogEntry   (NTOSKRNL.EXE.@)
 */
void WINAPI IoWriteErrorLogEntry( void *entry )
{
    TRACE( "entry %p.\n", entry );
}

/* ---------- PnP / IRP helpers ---------- */

/***********************************************************************
 *           IoUnregisterPlugPlayNotificationEx   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI IoUnregisterPlugPlayNotificationEx( void *entry )
{
    return IoUnregisterPlugPlayNotification( entry );
}

/***********************************************************************
 *           IoGetRemainingStackSize   (NTOSKRNL.EXE.@)
 */
ULONG_PTR WINAPI IoGetRemainingStackSize(void)
{
    ULONG_PTR low, high;
    IoGetStackLimits( &low, &high );
    return (ULONG_PTR)&low - low;
}

/***********************************************************************
 *           IoSetCompletionRoutineEx   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI IoSetCompletionRoutineEx( DEVICE_OBJECT *device, IRP *irp, PIO_COMPLETION_ROUTINE routine,
                                          void *context, BOOLEAN on_success, BOOLEAN on_error,
                                          BOOLEAN on_cancel )
{
    IoSetCompletionRoutine( irp, routine, context, on_success, on_error, on_cancel );
    return STATUS_SUCCESS;
}

/***********************************************************************
 *           IoInvalidateDeviceState   (NTOSKRNL.EXE.@)
 */
void WINAPI IoInvalidateDeviceState( DEVICE_OBJECT *device )
{
    TRACE( "device %p.\n", device );
}

/***********************************************************************
 *           IoRegisterLastChanceShutdownNotification   (NTOSKRNL.EXE.@)
 */
NTSTATUS WINAPI IoRegisterLastChanceShutdownNotification( DEVICE_OBJECT *device )
{
    return STATUS_SUCCESS;
}

/* ---------- Interrupts and DPCs (no hardware interrupts in user space) ---------- */

/***********************************************************************
 *           KeRemoveQueueDpc   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI KeRemoveQueueDpc( KDPC *dpc )
{
    return FALSE;
}

/***********************************************************************
 *           KeSynchronizeExecution   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI KeSynchronizeExecution( void *interrupt, BOOLEAN (WINAPI *routine)(void *), void *context )
{
    return routine ? routine( context ) : FALSE;
}

/***********************************************************************
 *           KeAcquireInterruptSpinLock   (NTOSKRNL.EXE.@)
 */
KIRQL WINAPI KeAcquireInterruptSpinLock( void *interrupt )
{
    return 0;
}

/***********************************************************************
 *           KeReleaseInterruptSpinLock   (NTOSKRNL.EXE.@)
 */
void WINAPI KeReleaseInterruptSpinLock( void *interrupt, KIRQL irql )
{
}

/* ---------- Memory ---------- */

/***********************************************************************
 *           MmIsDriverVerifying   (NTOSKRNL.EXE.@)
 */
BOOLEAN WINAPI MmIsDriverVerifying( DRIVER_OBJECT *driver )
{
    return FALSE;
}

/***********************************************************************
 *           MmLockPagableDataSection   (NTOSKRNL.EXE.@)
 *
 * Nothing is paged out from under a user-space driver: the address is its own handle.
 */
void * WINAPI MmLockPagableDataSection( void *address )
{
    return address;
}

/***********************************************************************
 *           MmSizeOfMdl   (NTOSKRNL.EXE.@)
 */
SIZE_T WINAPI MmSizeOfMdl( void *base, SIZE_T length )
{
    return sizeof(MDL) + sizeof(PFN_NUMBER) * ADDRESS_AND_SIZE_TO_SPAN_PAGES( base, length );
}

/***********************************************************************
 *           IoBuildPartialMdl   (NTOSKRNL.EXE.@)
 *
 * MDLs describe plain process memory here, so a partial MDL just points into the same range.
 */
void WINAPI IoBuildPartialMdl( MDL *source, MDL *target, void *va, ULONG length )
{
    ULONG_PTR offset = (ULONG_PTR)va - (ULONG_PTR)source->StartVa - source->ByteOffset;

    if (!length) length = source->ByteCount - (ULONG)offset;
    MmInitializeMdl( target, va, length );
    target->MdlFlags = MDL_PARTIAL | (source->MdlFlags & MDL_SOURCE_IS_NONPAGED_POOL);
    if (source->MappedSystemVa)
    {
        target->MappedSystemVa = (char *)source->MappedSystemVa + offset;
        target->MdlFlags |= MDL_MAPPED_TO_SYSTEM_VA | MDL_PARTIAL_HAS_BEEN_MAPPED;
    }
    target->Process = source->Process;
}
