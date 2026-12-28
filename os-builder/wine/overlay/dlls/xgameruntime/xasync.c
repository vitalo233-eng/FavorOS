/*
 * Xbox Game runtime Library
 *  GDK Component: XTaskQueue and XAsync
 *
 * Copyright 2026 FavorOS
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

#include "private.h"
#include "wine/list.h"

WINE_DEFAULT_DEBUG_CHANNEL(gdkc);

/*
 * Task queues
 *
 * A queue is two ports (work, completion). A port owns the dispatch mode and,
 * for Manual and SerializedThreadPool, a list of pending callbacks. Composite
 * queues share ports with other queues, so ports are reference counted.
 */

struct tq_item
{
    struct list entry;
    struct XTaskQueuePortObject *port;
    XTaskQueueHandle queue;
    XTaskQueueCallback *callback;
    void *context;
};

struct XTaskQueuePortObject
{
    LONG ref;
    XTaskQueueDispatchMode mode;
    CRITICAL_SECTION cs;
    struct list items;
    struct list monitors;  /* tq_monitor entries bound to this port, protected by monitor_cs */
    HANDLE ready;          /* manual-reset, set while items is non-empty (Manual mode) */
    BOOL draining;         /* SerializedThreadPool worker is running */
    LONG inflight;         /* submitted, not yet finished callbacks */
    HANDLE idle;           /* manual-reset, set while inflight == 0 */
    BOOL terminated;
};

struct tq_monitor
{
    struct list port_entry;
    struct list queue_entry;
    struct XTaskQueuePortObject *port;
    XTaskQueueHandle queue;
    XTaskQueuePort port_index;
    UINT64 token;
    XTaskQueueMonitorCallback *callback;
    void *context;
};

struct tq_waiter
{
    struct list entry;
    HANDLE wait;
    XTaskQueueHandle queue;
    XTaskQueuePort port;
    XTaskQueueCallback *callback;
    void *context;
};

struct XTaskQueueObject
{
    LONG ref;
    struct XTaskQueuePortObject *ports[2];
    CRITICAL_SECTION cs;
    struct list monitors;
    struct list waiters;
    UINT64 next_token;
    BOOL terminated;
};

static CRITICAL_SECTION process_queue_cs;
static CRITICAL_SECTION_DEBUG process_queue_cs_debug =
{
    0, 0, &process_queue_cs,
    { &process_queue_cs_debug.ProcessLocksList, &process_queue_cs_debug.ProcessLocksList },
      0, 0, { (DWORD_PTR)(__FILE__ ": process_queue_cs") }
};
static CRITICAL_SECTION process_queue_cs = { &process_queue_cs_debug, -1, 0, 0, 0, 0 };
static XTaskQueueHandle process_queue;
static BOOL process_queue_cleared;

static CRITICAL_SECTION monitor_cs;
static CRITICAL_SECTION_DEBUG monitor_cs_debug =
{
    0, 0, &monitor_cs,
    { &monitor_cs_debug.ProcessLocksList, &monitor_cs_debug.ProcessLocksList },
      0, 0, { (DWORD_PTR)(__FILE__ ": monitor_cs") }
};
static CRITICAL_SECTION monitor_cs = { &monitor_cs_debug, -1, 0, 0, 0, 0 };

static struct XTaskQueuePortObject *port_create( XTaskQueueDispatchMode mode )
{
    struct XTaskQueuePortObject *port;

    if (mode > XTaskQueueDispatchMode_Immediate) return NULL;
    if (!(port = calloc( 1, sizeof(*port) ))) return NULL;
    port->ref = 1;
    port->mode = mode;
    InitializeCriticalSectionEx( &port->cs, 0, RTL_CRITICAL_SECTION_FLAG_FORCE_DEBUG_INFO );
    port->cs.DebugInfo->Spare[0] = (DWORD_PTR)(__FILE__ ": port.cs");
    list_init( &port->items );
    list_init( &port->monitors );
    port->ready = CreateEventW( NULL, TRUE, FALSE, NULL );
    port->idle = CreateEventW( NULL, TRUE, TRUE, NULL );
    return port;
}

static void port_addref( struct XTaskQueuePortObject *port )
{
    InterlockedIncrement( &port->ref );
}

static void port_release( struct XTaskQueuePortObject *port )
{
    if (InterlockedDecrement( &port->ref )) return;
    port->cs.DebugInfo->Spare[0] = 0;
    DeleteCriticalSection( &port->cs );
    CloseHandle( port->ready );
    CloseHandle( port->idle );
    free( port );
}

static void queue_addref( XTaskQueueHandle queue )
{
    InterlockedIncrement( &queue->ref );
}

static void queue_release( XTaskQueueHandle queue )
{
    struct tq_monitor *monitor, *next;

    if (InterlockedDecrement( &queue->ref )) return;
    EnterCriticalSection( &monitor_cs );
    LIST_FOR_EACH_ENTRY_SAFE( monitor, next, &queue->monitors, struct tq_monitor, queue_entry )
    {
        list_remove( &monitor->port_entry );
        list_remove( &monitor->queue_entry );
        free( monitor );
    }
    LeaveCriticalSection( &monitor_cs );
    port_release( queue->ports[0] );
    port_release( queue->ports[1] );
    queue->cs.DebugInfo->Spare[0] = 0;
    DeleteCriticalSection( &queue->cs );
    free( queue );
}

static XTaskQueueHandle queue_create( struct XTaskQueuePortObject *work, struct XTaskQueuePortObject *completion )
{
    XTaskQueueHandle queue;

    if (!(queue = calloc( 1, sizeof(*queue) ))) return NULL;
    queue->ref = 1;
    queue->ports[XTaskQueuePort_Work] = work;
    queue->ports[XTaskQueuePort_Completion] = completion;
    InitializeCriticalSectionEx( &queue->cs, 0, RTL_CRITICAL_SECTION_FLAG_FORCE_DEBUG_INFO );
    queue->cs.DebugInfo->Spare[0] = (DWORD_PTR)(__FILE__ ": queue.cs");
    list_init( &queue->monitors );
    list_init( &queue->waiters );
    queue->next_token = 1;
    return queue;
}

/* Returns a referenced queue: the given one, or the process default one. */
static XTaskQueueHandle queue_resolve( XTaskQueueHandle queue )
{
    if (queue)
    {
        queue_addref( queue );
        return queue;
    }

    EnterCriticalSection( &process_queue_cs );
    if (!process_queue && !process_queue_cleared)
    {
        struct XTaskQueuePortObject *work = port_create( XTaskQueueDispatchMode_ThreadPool );
        struct XTaskQueuePortObject *completion = port_create( XTaskQueueDispatchMode_ThreadPool );
        if (work && completion) process_queue = queue_create( work, completion );
        if (!process_queue)
        {
            if (work) port_release( work );
            if (completion) port_release( completion );
        }
    }
    if ((queue = process_queue)) queue_addref( queue );
    LeaveCriticalSection( &process_queue_cs );
    return queue;
}

static void item_finish( struct tq_item *item )
{
    struct XTaskQueuePortObject *port = item->port;

    if (!InterlockedDecrement( &port->inflight )) SetEvent( port->idle );
    queue_release( item->queue );
    port_release( port );
    free( item );
}

static void item_run( struct tq_item *item, BOOLEAN canceled )
{
    TRACE( "callback %p, context %p, canceled %d.\n", item->callback, item->context, canceled );
    item->callback( item->context, canceled );
    item_finish( item );
}

static void CALLBACK threadpool_item_cb( TP_CALLBACK_INSTANCE *instance, void *context )
{
    struct tq_item *item = context;
    item_run( item, item->port->terminated );
}

static void CALLBACK serialized_drain_cb( TP_CALLBACK_INSTANCE *instance, void *context )
{
    struct XTaskQueuePortObject *port = context;
    struct list *entry;

    for (;;)
    {
        EnterCriticalSection( &port->cs );
        if (!(entry = list_head( &port->items )))
        {
            port->draining = FALSE;
            LeaveCriticalSection( &port->cs );
            break;
        }
        list_remove( entry );
        LeaveCriticalSection( &port->cs );
        item_run( LIST_ENTRY( entry, struct tq_item, entry ), port->terminated );
    }
    port_release( port );
}

struct tq_monitor_snap
{
    XTaskQueueHandle queue;
    XTaskQueuePort port_index;
    XTaskQueueMonitorCallback *callback;
    void *context;
};

static BOOL queue_try_addref( XTaskQueueHandle queue )
{
    LONG ref;

    for (;;)
    {
        ref = queue->ref;
        if (ref <= 0) return FALSE;
        if (InterlockedCompareExchange( &queue->ref, ref + 1, ref ) == ref) return TRUE;
    }
}

static void port_notify_monitors( struct XTaskQueuePortObject *port, XTaskQueueHandle submit_queue, XTaskQueuePort submit_which )
{
    struct tq_monitor_snap stack_snap[8], *snap = stack_snap;
    struct tq_monitor *monitor;
    unsigned int cap = ARRAY_SIZE(stack_snap), count = 0, i;

    EnterCriticalSection( &monitor_cs );
    LIST_FOR_EACH_ENTRY( monitor, &port->monitors, struct tq_monitor, port_entry )
    {
        if (!queue_try_addref( monitor->queue )) continue;
        if (count == cap)
        {
            unsigned int new_cap = cap * 2;
            struct tq_monitor_snap *grown = (snap == stack_snap)
                ? malloc( new_cap * sizeof(*grown) )
                : realloc( snap, new_cap * sizeof(*grown) );
            if (!grown)
            {
                queue_release( monitor->queue );
                break;
            }
            if (snap == stack_snap) memcpy( grown, stack_snap, count * sizeof(*grown) );
            snap = grown;
            cap = new_cap;
        }
        snap[count].queue = monitor->queue;
        snap[count].port_index = (monitor->queue == submit_queue && monitor->queue->ports[0] == monitor->queue->ports[1])
            ? submit_which : monitor->port_index;
        snap[count].callback = monitor->callback;
        snap[count].context = monitor->context;
        count++;
    }
    LeaveCriticalSection( &monitor_cs );

    for (i = 0; i < count; i++)
    {
        snap[i].callback( snap[i].context, snap[i].queue, snap[i].port_index );
        queue_release( snap[i].queue );
    }
    if (snap != stack_snap) free( snap );
}

static HRESULT queue_submit_now( XTaskQueueHandle queue, XTaskQueuePort which, void *context, XTaskQueueCallback *callback )
{
    struct XTaskQueuePortObject *port;
    struct tq_item *item;

    if (which > XTaskQueuePort_Completion || !callback) return E_INVALIDARG;
    port = queue->ports[which];
    if (queue->terminated || port->terminated) return E_ABORT;

    if (port->mode == XTaskQueueDispatchMode_Immediate)
    {
        callback( context, FALSE );
        return S_OK;
    }

    if (!(item = calloc( 1, sizeof(*item) ))) return E_OUTOFMEMORY;
    item->port = port;
    item->queue = queue;
    item->callback = callback;
    item->context = context;
    port_addref( port );
    queue_addref( queue );
    if (InterlockedIncrement( &port->inflight ) == 1) ResetEvent( port->idle );

    switch (port->mode)
    {
    case XTaskQueueDispatchMode_ThreadPool:
        if (!TrySubmitThreadpoolCallback( threadpool_item_cb, item, NULL ))
        {
            item_finish( item );
            return HRESULT_FROM_WIN32( GetLastError() );
        }
        break;

    case XTaskQueueDispatchMode_SerializedThreadPool:
        EnterCriticalSection( &port->cs );
        list_add_tail( &port->items, &item->entry );
        if (!port->draining)
        {
            port->draining = TRUE;
            port_addref( port );
            if (!TrySubmitThreadpoolCallback( serialized_drain_cb, port, NULL ))
            {
                port->draining = FALSE;
                port_release( port );
            }
        }
        LeaveCriticalSection( &port->cs );
        break;

    default: /* Manual */
        EnterCriticalSection( &port->cs );
        list_add_tail( &port->items, &item->entry );
        SetEvent( port->ready );
        LeaveCriticalSection( &port->cs );
        break;
    }

    port_notify_monitors( port, queue, which );
    return S_OK;
}

struct tq_delayed
{
    XTaskQueueHandle queue;
    XTaskQueuePort port;
    XTaskQueueCallback *callback;
    void *context;
};

static void CALLBACK delayed_timer_cb( TP_CALLBACK_INSTANCE *instance, void *context, TP_TIMER *timer )
{
    struct tq_delayed *delayed = context;

    if (FAILED(queue_submit_now( delayed->queue, delayed->port, delayed->context, delayed->callback )))
        delayed->callback( delayed->context, TRUE );
    queue_release( delayed->queue );
    free( delayed );
    CloseThreadpoolTimer( timer );
}

HRESULT x_task_queue_submit( XTaskQueueHandle queue, XTaskQueuePort port, UINT32 delay_ms, void *context, XTaskQueueCallback *callback )
{
    struct tq_delayed *delayed;
    LARGE_INTEGER due;
    FILETIME ft;
    TP_TIMER *timer;
    HRESULT hr;

    if (!(queue = queue_resolve( queue ))) return E_INVALIDARG;

    if (!delay_ms)
    {
        hr = queue_submit_now( queue, port, context, callback );
        queue_release( queue );
        return hr;
    }

    if (!(delayed = malloc( sizeof(*delayed) )))
    {
        queue_release( queue );
        return E_OUTOFMEMORY;
    }
    delayed->queue = queue; /* reference moves to the timer */
    delayed->port = port;
    delayed->callback = callback;
    delayed->context = context;
    if (!(timer = CreateThreadpoolTimer( delayed_timer_cb, delayed, NULL )))
    {
        queue_release( queue );
        free( delayed );
        return HRESULT_FROM_WIN32( GetLastError() );
    }
    due.QuadPart = -(LONGLONG)delay_ms * 10000;
    ft.dwLowDateTime = due.u.LowPart;
    ft.dwHighDateTime = due.u.HighPart;
    SetThreadpoolTimer( timer, &ft, 0, 0 );
    return S_OK;
}

HRESULT x_task_queue_create( XTaskQueueDispatchMode work_mode, XTaskQueueDispatchMode completion_mode, XTaskQueueHandle *queue )
{
    struct XTaskQueuePortObject *work, *completion;

    if (!queue) return E_POINTER;
    work = port_create( work_mode );
    completion = port_create( completion_mode );
    if (work && completion && (*queue = queue_create( work, completion ))) return S_OK;
    if (work) port_release( work );
    if (completion) port_release( completion );
    return work_mode > XTaskQueueDispatchMode_Immediate || completion_mode > XTaskQueueDispatchMode_Immediate
           ? E_INVALIDARG : E_OUTOFMEMORY;
}

HRESULT x_task_queue_create_composite( XTaskQueuePortHandle work, XTaskQueuePortHandle completion, XTaskQueueHandle *queue )
{
    if (!work || !completion || !queue) return E_INVALIDARG;
    port_addref( work );
    port_addref( completion );
    if ((*queue = queue_create( work, completion ))) return S_OK;
    port_release( work );
    port_release( completion );
    return E_OUTOFMEMORY;
}

HRESULT x_task_queue_get_port( XTaskQueueHandle queue, XTaskQueuePort port, XTaskQueuePortHandle *handle )
{
    HRESULT hr = S_OK;

    if (port > XTaskQueuePort_Completion || !handle) return E_INVALIDARG;
    if (!(queue = queue_resolve( queue ))) return E_INVALIDARG;
    /* Ports live as long as the queue; callers keep the queue open while using the port. */
    *handle = queue->ports[port];
    queue_release( queue );
    return hr;
}

HRESULT x_task_queue_duplicate( XTaskQueueHandle queue, XTaskQueueHandle *duplicated )
{
    if (!queue || !duplicated) return E_INVALIDARG;
    queue_addref( queue );
    *duplicated = queue;
    return S_OK;
}

void x_task_queue_close( XTaskQueueHandle queue )
{
    if (queue) queue_release( queue );
}

BOOLEAN x_task_queue_dispatch( XTaskQueueHandle queue, XTaskQueuePort which, UINT32 timeout_ms )
{
    struct XTaskQueuePortObject *port;
    struct tq_item *item = NULL;
    struct list *entry;
    ULONGLONG deadline = timeout_ms == INFINITE ? 0 : GetTickCount64() + timeout_ms;

    if (which > XTaskQueuePort_Completion) return FALSE;
    if (!(queue = queue_resolve( queue ))) return FALSE;
    port = queue->ports[which];
    if (port->mode != XTaskQueueDispatchMode_Manual)
    {
        queue_release( queue );
        return FALSE;
    }

    for (;;)
    {
        EnterCriticalSection( &port->cs );
        if ((entry = list_head( &port->items )))
        {
            list_remove( entry );
            item = LIST_ENTRY( entry, struct tq_item, entry );
        }
        if (list_empty( &port->items )) ResetEvent( port->ready );
        LeaveCriticalSection( &port->cs );
        if (item || !timeout_ms) break;
        if (timeout_ms == INFINITE)
            WaitForSingleObject( port->ready, INFINITE );
        else
        {
            ULONGLONG now = GetTickCount64();
            if (now >= deadline) break;
            if (WaitForSingleObject( port->ready, deadline - now ) == WAIT_TIMEOUT) break;
        }
    }

    queue_release( queue );
    if (!item) return FALSE;
    item_run( item, port->terminated );
    return TRUE;
}

static void CALLBACK waiter_cb( void *context, BOOLEAN timed_out )
{
    struct tq_waiter *waiter = context;
    if (FAILED(queue_submit_now( waiter->queue, waiter->port, waiter->context, waiter->callback )))
        waiter->callback( waiter->context, TRUE );
}

HRESULT x_task_queue_register_waiter( XTaskQueueHandle queue, XTaskQueuePort port, HANDLE handle, void *context,
                                      XTaskQueueCallback *callback, XTaskQueueRegistrationToken *token )
{
    struct tq_waiter *waiter;

    if (!handle || !callback || !token || port > XTaskQueuePort_Completion) return E_INVALIDARG;
    if (!(queue = queue_resolve( queue ))) return E_INVALIDARG;
    if (!(waiter = calloc( 1, sizeof(*waiter) )))
    {
        queue_release( queue );
        return E_OUTOFMEMORY;
    }
    waiter->queue = queue;
    waiter->port = port;
    waiter->callback = callback;
    waiter->context = context;
    if (!RegisterWaitForSingleObject( &waiter->wait, handle, waiter_cb, waiter, INFINITE, WT_EXECUTEONLYONCE ))
    {
        HRESULT hr = HRESULT_FROM_WIN32( GetLastError() );
        queue_release( queue );
        free( waiter );
        return hr;
    }
    EnterCriticalSection( &queue->cs );
    list_add_tail( &queue->waiters, &waiter->entry );
    LeaveCriticalSection( &queue->cs );
    token->token = (UINT_PTR)waiter;
    return S_OK;
}

void x_task_queue_unregister_waiter( XTaskQueueHandle queue, XTaskQueueRegistrationToken token )
{
    struct tq_waiter *waiter = (struct tq_waiter *)(UINT_PTR)token.token, *cur;
    BOOL found = FALSE;

    if (!waiter || !(queue = queue_resolve( queue ))) return;
    EnterCriticalSection( &queue->cs );
    LIST_FOR_EACH_ENTRY( cur, &queue->waiters, struct tq_waiter, entry )
        if (cur == waiter) { found = TRUE; list_remove( &cur->entry ); break; }
    LeaveCriticalSection( &queue->cs );
    if (found)
    {
        UnregisterWaitEx( waiter->wait, INVALID_HANDLE_VALUE );
        queue_release( waiter->queue );
        free( waiter );
    }
    queue_release( queue );
}

HRESULT x_task_queue_register_monitor( XTaskQueueHandle queue, void *context, XTaskQueueMonitorCallback *callback,
                                       XTaskQueueRegistrationToken *token )
{
    struct tq_monitor *m_work, *m_comp = NULL;
    BOOL shared_port;

    if (!callback || !token) return E_INVALIDARG;
    if (!(queue = queue_resolve( queue ))) return E_INVALIDARG;
    shared_port = (queue->ports[XTaskQueuePort_Work] == queue->ports[XTaskQueuePort_Completion]);
    if (!(m_work = calloc( 1, sizeof(*m_work) )) || (!shared_port && !(m_comp = calloc( 1, sizeof(*m_comp) ))))
    {
        free( m_work );
        free( m_comp );
        queue_release( queue );
        return E_OUTOFMEMORY;
    }

    EnterCriticalSection( &monitor_cs );
    token->token = queue->next_token++;
    m_work->port = queue->ports[XTaskQueuePort_Work];
    m_work->queue = queue;
    m_work->port_index = XTaskQueuePort_Work;
    m_work->token = token->token;
    m_work->callback = callback;
    m_work->context = context;
    list_add_tail( &m_work->port->monitors, &m_work->port_entry );
    list_add_tail( &queue->monitors, &m_work->queue_entry );

    if (m_comp)
    {
        m_comp->port = queue->ports[XTaskQueuePort_Completion];
        m_comp->queue = queue;
        m_comp->port_index = XTaskQueuePort_Completion;
        m_comp->token = token->token;
        m_comp->callback = callback;
        m_comp->context = context;
        list_add_tail( &m_comp->port->monitors, &m_comp->port_entry );
        list_add_tail( &queue->monitors, &m_comp->queue_entry );
    }
    LeaveCriticalSection( &monitor_cs );
    queue_release( queue );
    return S_OK;
}

void x_task_queue_unregister_monitor( XTaskQueueHandle queue, XTaskQueueRegistrationToken token )
{
    struct tq_monitor *monitor, *next;

    if (!(queue = queue_resolve( queue ))) return;
    EnterCriticalSection( &monitor_cs );
    LIST_FOR_EACH_ENTRY_SAFE( monitor, next, &queue->monitors, struct tq_monitor, queue_entry )
    {
        if (monitor->token != token.token) continue;
        list_remove( &monitor->port_entry );
        list_remove( &monitor->queue_entry );
        free( monitor );
    }
    LeaveCriticalSection( &monitor_cs );
    queue_release( queue );
}

struct tq_terminate
{
    XTaskQueueHandle queue;
    XTaskQueueTerminatedCallback *callback;
    void *context;
};

static void port_cancel_pending( struct XTaskQueuePortObject *port )
{
    struct list *entry;

    port->terminated = TRUE;
    if (port->mode != XTaskQueueDispatchMode_Manual) return;
    for (;;)
    {
        EnterCriticalSection( &port->cs );
        if ((entry = list_head( &port->items ))) list_remove( entry );
        else ResetEvent( port->ready );
        LeaveCriticalSection( &port->cs );
        if (!entry) break;
        item_run( LIST_ENTRY( entry, struct tq_item, entry ), TRUE );
    }
}

static void terminate_finish( struct tq_terminate *term )
{
    WaitForSingleObject( term->queue->ports[0]->idle, INFINITE );
    WaitForSingleObject( term->queue->ports[1]->idle, INFINITE );
    if (term->callback) term->callback( term->context );
    queue_release( term->queue );
    free( term );
}

static void CALLBACK terminate_cb( TP_CALLBACK_INSTANCE *instance, void *context )
{
    terminate_finish( context );
}

HRESULT x_task_queue_terminate( XTaskQueueHandle queue, BOOLEAN wait, void *context, XTaskQueueTerminatedCallback *callback )
{
    struct tq_waiter *waiter, *next;
    struct tq_terminate *term;
    struct list waiters;

    if (!(queue = queue_resolve( queue ))) return E_INVALIDARG;
    if (!(term = malloc( sizeof(*term) )))
    {
        queue_release( queue );
        return E_OUTOFMEMORY;
    }
    term->queue = queue;
    term->callback = callback;
    term->context = context;

    queue->terminated = TRUE;
    EnterCriticalSection( &queue->cs );
    list_init( &waiters );
    list_move_tail( &waiters, &queue->waiters );
    LeaveCriticalSection( &queue->cs );
    LIST_FOR_EACH_ENTRY_SAFE( waiter, next, &waiters, struct tq_waiter, entry )
    {
        UnregisterWaitEx( waiter->wait, INVALID_HANDLE_VALUE );
        queue_release( waiter->queue );
        free( waiter );
    }

    port_cancel_pending( queue->ports[XTaskQueuePort_Work] );
    port_cancel_pending( queue->ports[XTaskQueuePort_Completion] );

    if (wait) terminate_finish( term );
    else if (!TrySubmitThreadpoolCallback( terminate_cb, term, NULL )) terminate_finish( term );
    return S_OK;
}

BOOLEAN x_task_queue_get_process_queue( XTaskQueueHandle *queue )
{
    XTaskQueueHandle cur = queue_resolve( NULL );
    *queue = cur;
    return cur != NULL;
}

void x_task_queue_set_process_queue( XTaskQueueHandle queue )
{
    XTaskQueueHandle old;

    if (queue) queue_addref( queue );
    EnterCriticalSection( &process_queue_cs );
    old = process_queue;
    process_queue = queue;
    process_queue_cleared = !queue;
    LeaveCriticalSection( &process_queue_cs );
    if (old) queue_release( old );
}

/*
 * XAsync
 *
 * The caller owns the XAsyncBlock. internal[0] points to our state while the
 * call is in flight, internal[1] keeps the status after the state is gone.
 */

#define ASYNC_SIGNATURE ((void *)(UINT_PTR)0x58415359 /* XASY */)

struct async_state
{
    LONG ref;
    XAsyncBlock *block;
    XAsyncProvider *provider;
    void *context;
    const void *identity;
    const char *name;
    XTaskQueueHandle queue;
    HANDLE done;
    SIZE_T needed;
    BOOL result_pending;    /* completed with data waiting for GetResult */
    LONG work_queued;
};

static CRITICAL_SECTION async_cs;
static CRITICAL_SECTION_DEBUG async_cs_debug =
{
    0, 0, &async_cs,
    { &async_cs_debug.ProcessLocksList, &async_cs_debug.ProcessLocksList },
      0, 0, { (DWORD_PTR)(__FILE__ ": async_cs") }
};
static CRITICAL_SECTION async_cs = { &async_cs_debug, -1, 0, 0, 0, 0 };

static inline HRESULT block_status( XAsyncBlock *block )
{
    return (HRESULT)(LONG_PTR)block->internal[1];
}

static inline void block_set_status( XAsyncBlock *block, HRESULT hr )
{
    block->internal[1] = (void *)(LONG_PTR)hr;
}

static void async_release( struct async_state *state )
{
    if (InterlockedDecrement( &state->ref )) return;
    if (state->queue) queue_release( state->queue );
    CloseHandle( state->done );
    free( state );
}

/* Takes a reference; NULL when the block has no call attached. */
static struct async_state *async_get( XAsyncBlock *block )
{
    struct async_state *state = NULL;

    EnterCriticalSection( &async_cs );
    if (block->internal[2] == ASYNC_SIGNATURE && (state = block->internal[0]))
        InterlockedIncrement( &state->ref );
    LeaveCriticalSection( &async_cs );
    return state;
}

/* Detaches the state from the block and runs Cleanup once. */
static void async_detach( struct async_state *state )
{
    XAsyncProviderData data = { state->block, 0, NULL, state->context };
    BOOL detach;

    EnterCriticalSection( &async_cs );
    if ((detach = state->block->internal[0] == state)) state->block->internal[0] = NULL;
    LeaveCriticalSection( &async_cs );
    if (!detach) return;
    state->provider( XAsyncOp_Cleanup, &data );
    async_release( state );
}

static void WINAPI async_completion_cb( void *context, BOOLEAN canceled )
{
    struct async_state *state = context;
    XAsyncBlock *block = state->block;

    if (block->callback) block->callback( block );
    SetEvent( state->done );
    async_release( state );
}

void x_async_complete( XAsyncBlock *block, HRESULT result, SIZE_T needed )
{
    struct async_state *state;
    XAsyncBlock *callback_block;

    TRACE( "block %p, result %#lx, needed %Iu.\n", block, result, needed );

    if (result == E_PENDING) return;
    if (!(state = async_get( block ))) return;

    EnterCriticalSection( &async_cs );
    if (block_status( block ) != E_PENDING)
    {
        LeaveCriticalSection( &async_cs );
        async_release( state );
        return;
    }
    state->needed = SUCCEEDED(result) ? needed : 0;
    state->result_pending = SUCCEEDED(result) && needed;
    block_set_status( block, result );
    LeaveCriticalSection( &async_cs );

    if (!state->result_pending) async_detach( state );

    callback_block = block;
    if (callback_block->callback)
    {
        /* the state reference we hold moves to the completion callback */
        if (SUCCEEDED(x_task_queue_submit( state->queue, XTaskQueuePort_Completion, 0, state, async_completion_cb ))) return;
        callback_block->callback( callback_block );
    }
    SetEvent( state->done );
    async_release( state );
}

static void WINAPI async_work_cb( void *context, BOOLEAN canceled )
{
    struct async_state *state = context;
    XAsyncProviderData data = { state->block, 0, NULL, state->context };
    HRESULT hr;

    InterlockedExchange( &state->work_queued, 0 );
    if (canceled) x_async_complete( state->block, E_ABORT, 0 );
    else if (block_status( state->block ) == E_PENDING)
    {
        hr = state->provider( XAsyncOp_DoWork, &data );
        if (hr != E_PENDING) x_async_complete( state->block, hr, 0 );
    }
    async_release( state );
}

HRESULT x_async_schedule( XAsyncBlock *block, UINT32 delay_ms )
{
    struct async_state *state;
    HRESULT hr;

    TRACE( "block %p, delay %u.\n", block, delay_ms );

    if (!(state = async_get( block ))) return E_INVALIDARG;
    if (block_status( block ) != E_PENDING)
    {
        async_release( state );
        return E_ILLEGAL_METHOD_CALL;
    }
    InterlockedExchange( &state->work_queued, 1 );
    /* our reference moves to the work callback */
    if (FAILED(hr = x_task_queue_submit( state->queue, XTaskQueuePort_Work, delay_ms, state, async_work_cb )))
        async_release( state );
    return hr;
}

HRESULT x_async_begin( XAsyncBlock *block, void *context, const void *identity, const char *name, XAsyncProvider *provider )
{
    XAsyncProviderData data = { block, 0, NULL, context };
    struct async_state *state;
    XTaskQueueHandle queue;
    HRESULT hr;

    TRACE( "block %p, context %p, identity %p, name %s, provider %p.\n", block, context, identity, debugstr_a(name), provider );

    if (!block || !provider) return E_INVALIDARG;
    if (block->internal[2] == ASYNC_SIGNATURE && block->internal[0]) return E_INVALIDARG; /* block still in use */
    if (!(queue = queue_resolve( block->queue ))) return E_INVALIDARG;
    if (!(state = calloc( 1, sizeof(*state) )))
    {
        queue_release( queue );
        return E_OUTOFMEMORY;
    }
    state->ref = 1; /* owned by the block until detached */
    state->block = block;
    state->provider = provider;
    state->context = context;
    state->identity = identity;
    state->name = name;
    state->queue = queue;
    state->done = CreateEventW( NULL, TRUE, FALSE, NULL );

    EnterCriticalSection( &async_cs );
    block->internal[0] = state;
    block_set_status( block, E_PENDING );
    block->internal[2] = ASYNC_SIGNATURE;
    LeaveCriticalSection( &async_cs );

    if (FAILED(hr = provider( XAsyncOp_Begin, &data )))
    {
        EnterCriticalSection( &async_cs );
        block->internal[0] = NULL;
        block_set_status( block, hr );
        LeaveCriticalSection( &async_cs );
        data.async = block;
        provider( XAsyncOp_Cleanup, &data );
        async_release( state );
    }
    return hr;
}

HRESULT x_async_get_status( XAsyncBlock *block, BOOLEAN wait )
{
    struct async_state *state;
    HRESULT hr;

    if (!block) return E_INVALIDARG;
    if (block->internal[2] != ASYNC_SIGNATURE) return E_INVALIDARG;
    hr = block_status( block );
    if (hr != E_PENDING || !wait) return hr;
    if (!(state = async_get( block ))) return block_status( block );
    WaitForSingleObject( state->done, INFINITE );
    async_release( state );
    return block_status( block );
}

HRESULT x_async_get_result_size( XAsyncBlock *block, SIZE_T *size )
{
    struct async_state *state;
    HRESULT hr;

    if (!block || !size) return E_INVALIDARG;
    if ((hr = x_async_get_status( block, FALSE ))) return hr;
    *size = 0;
    if ((state = async_get( block )))
    {
        if (state->result_pending) *size = state->needed;
        async_release( state );
    }
    return S_OK;
}

HRESULT x_async_get_result( XAsyncBlock *block, const void *identity, SIZE_T size, void *buffer, SIZE_T *used )
{
    struct async_state *state;
    XAsyncProviderData data;
    HRESULT hr;

    TRACE( "block %p, identity %p, size %Iu, buffer %p, used %p.\n", block, identity, size, buffer, used );

    if (used) *used = 0;
    if (!block) return E_INVALIDARG;
    if ((hr = x_async_get_status( block, FALSE ))) return hr;
    if (!(state = async_get( block ))) return S_OK; /* completed without a payload */

    if (identity && state->identity && identity != state->identity)
    {
        WARN( "identity mismatch %p != %p (%s).\n", identity, state->identity, debugstr_a(state->name) );
        async_release( state );
        return E_INVALIDARG;
    }
    if (!state->result_pending)
    {
        async_release( state );
        return S_OK;
    }
    if (size < state->needed)
    {
        async_release( state );
        return E_NOT_SUFFICIENT_BUFFER;
    }

    data.async = block;
    data.bufferSize = state->needed;
    data.buffer = buffer;
    data.context = state->context;
    hr = state->provider( XAsyncOp_GetResult, &data );
    if (used && SUCCEEDED(hr)) *used = state->needed;
    state->result_pending = FALSE;
    async_detach( state );
    async_release( state );
    return hr;
}

void x_async_cancel( XAsyncBlock *block )
{
    struct async_state *state;
    XAsyncProviderData data;

    TRACE( "block %p.\n", block );

    if (!block || !(state = async_get( block ))) return;
    if (block_status( block ) == E_PENDING)
    {
        data.async = block;
        data.bufferSize = 0;
        data.buffer = NULL;
        data.context = state->context;
        state->provider( XAsyncOp_Cancel, &data );
        x_async_complete( block, E_ABORT, 0 );
    }
    async_release( state );
}

static HRESULT WINAPI async_run_provider( XAsyncOp op, const XAsyncProviderData *data )
{
    XAsyncWork *work = data->context;

    switch (op)
    {
    case XAsyncOp_Begin:  return x_async_schedule( data->async, 0 );
    case XAsyncOp_DoWork: return work( data->async );
    default:              return S_OK;
    }
}

HRESULT x_async_run( XAsyncBlock *block, XAsyncWork *work )
{
    if (!work) return E_INVALIDARG;
    return x_async_begin( block, work, (const void *)async_run_provider, "XAsyncRun", async_run_provider );
}
