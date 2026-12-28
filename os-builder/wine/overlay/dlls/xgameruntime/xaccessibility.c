/*
 * Xbox Game runtime Library
 *  GDK Component: System API -> XAccessibility and XSpeechSynthesis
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

#include "private.h"

struct x_accessibility
{
    IXAccessibilityImpl2 IXAccessibilityImpl2_iface;
    LONG ref;
};

WINE_DEFAULT_DEBUG_CHANNEL(gdkc);

static inline struct x_accessibility *impl_from_IXAccessibilityImpl2( IXAccessibilityImpl2 *iface )
{
    return CONTAINING_RECORD( iface, struct x_accessibility, IXAccessibilityImpl2_iface );
}

static HRESULT WINAPI x_accessibility_QueryInterface( IXAccessibilityImpl2 *iface, REFIID iid, void **out )
{
    struct x_accessibility *impl = impl_from_IXAccessibilityImpl2( iface );

    TRACE( "iface %p, iid %s, out %p.\n", iface, debugstr_guid( iid ), out );

    if (IsEqualGUID( iid, &IID_IUnknown             ) ||
        IsEqualGUID( iid, &IID_IXAccessibilityImpl  ) ||
        IsEqualGUID( iid, &IID_IXAccessibilityImpl2 ))
    {
        IXAccessibilityImpl_AddRef( *out = &impl->IXAccessibilityImpl2_iface );
        return S_OK;
    }

    FIXME( "%s not implemented, returning E_NOINTERFACE.\n", debugstr_guid( iid ) );
    *out = NULL;
    return E_NOINTERFACE;
}

static ULONG WINAPI x_accessibility_AddRef( IXAccessibilityImpl2 *iface )
{
    struct x_accessibility *impl = impl_from_IXAccessibilityImpl2( iface );
    ULONG ref = InterlockedIncrement( &impl->ref );
    TRACE( "iface %p increasing refcount to %lu.\n", iface, ref );
    return ref;
}

static ULONG WINAPI x_accessibility_Release( IXAccessibilityImpl2 *iface )
{
    struct x_accessibility *impl = impl_from_IXAccessibilityImpl2( iface );
    ULONG ref = InterlockedDecrement( &impl->ref );
    TRACE( "iface %p decreasing refcount to %lu.\n", iface, ref );
    return ref;
}

struct XSpeechSynthesizer
{
    LONG active;
};

struct XSpeechSynthesizerStream
{
    BYTE wav[44];
};

static LONG next_hypothesis_id;

/* Minimal valid 44-byte RIFF/WAVE header (16 kHz, 16-bit mono PCM, 0 data bytes). */
static const BYTE silent_wav_header[44] =
{
    'R', 'I', 'F', 'F',  36, 0, 0, 0,
    'W', 'A', 'V', 'E',
    'f', 'm', 't', ' ',  16, 0, 0, 0,
      1, 0,               /* PCM */
      1, 0,               /* 1 channel */
    0x80, 0x3e, 0, 0,     /* 16000 Hz */
    0x00, 0x7d, 0, 0,     /* 32000 B/s */
      2, 0,               /* block align */
     16, 0,               /* bits per sample */
    'd', 'a', 't', 'a',   0, 0, 0, 0,
};

static HRESULT WINAPI x_accessibility_XClosedCaptionGetProperties( IXAccessibilityImpl2 *iface, XClosedCaptionProperties *properties )
{
    TRACE( "iface %p, properties %p.\n", iface, properties );
    if (!properties) return E_INVALIDARG;
    memset( properties, 0, sizeof(*properties) );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XClosedCaptionSetEnabled( IXAccessibilityImpl2 *iface, BOOLEAN enabled )
{
    TRACE( "iface %p, enabled %d.\n", iface, enabled );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XHighContrastGetMode( IXAccessibilityImpl2 *iface, XHighContrastMode *mode )
{
    TRACE( "iface %p, mode %p.\n", iface, mode );
    if (!mode) return E_INVALIDARG;
    *mode = XHighContrastMode_Off;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechToTextSetPositionHint( IXAccessibilityImpl2 *iface, XSpeechToTextPositionHint position )
{
    TRACE( "iface %p, position %d.\n", iface, position );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechToTextSendString( IXAccessibilityImpl2 *iface, const char *speakerName, const char *content, XSpeechToTextType type )
{
    TRACE( "iface %p, speakerName %s, content %s, type %d.\n", iface, debugstr_a( speakerName ), debugstr_a( content ), type );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerEnumerateInstalledVoices( IXAccessibilityImpl2 *iface, void *context, XSpeechSynthesizerInstalledVoicesCallback *callback )
{
    TRACE( "iface %p, context %p, callback %p.\n", iface, context, callback );
    if (!callback) return E_INVALIDARG;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerCreate( IXAccessibilityImpl2 *iface, XSpeechSynthesizerHandle *speechSynthesizer )
{
    struct XSpeechSynthesizer *synth;

    TRACE( "iface %p, speechSynthesizer %p.\n", iface, speechSynthesizer );
    if (!speechSynthesizer) return E_INVALIDARG;
    if (!(synth = calloc( 1, sizeof(*synth) ))) return E_OUTOFMEMORY;
    synth->active = 1;
    *speechSynthesizer = synth;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerCloseHandle( IXAccessibilityImpl2 *iface, XSpeechSynthesizerHandle speechSynthesizer )
{
    TRACE( "iface %p, speechSynthesizer %p.\n", iface, speechSynthesizer );
    free( speechSynthesizer );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerSetDefaultVoice( IXAccessibilityImpl2 *iface, XSpeechSynthesizerHandle speechSynthesizer )
{
    TRACE( "iface %p, speechSynthesizer %p.\n", iface, speechSynthesizer );
    if (!speechSynthesizer) return E_INVALIDARG;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerSetCustomVoice( IXAccessibilityImpl2 *iface, XSpeechSynthesizerHandle speechSynthesizer, const char *voiceId )
{
    TRACE( "iface %p, speechSynthesizer %p, voiceId %s.\n", iface, speechSynthesizer, debugstr_a( voiceId ) );
    if (!speechSynthesizer || !voiceId) return E_INVALIDARG;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerCreateStreamFromText( IXAccessibilityImpl2 *iface, XSpeechSynthesizerHandle speechSynthesizer, const char *text, XSpeechSynthesizerStreamHandle *speechSynthesisStream )
{
    struct XSpeechSynthesizerStream *stream;

    TRACE( "iface %p, speechSynthesizer %p, text %s, speechSynthesisStream %p.\n", iface, speechSynthesizer, debugstr_a( text ), speechSynthesisStream );
    if (!speechSynthesizer || !text || !speechSynthesisStream) return E_INVALIDARG;
    if (!(stream = calloc( 1, sizeof(*stream) ))) return E_OUTOFMEMORY;
    memcpy( stream->wav, silent_wav_header, sizeof(stream->wav) );
    *speechSynthesisStream = stream;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerCloseStreamHandle( IXAccessibilityImpl2 *iface, XSpeechSynthesizerStreamHandle speechSynthesisStream )
{
    TRACE( "iface %p, speechSynthesisStream %p.\n", iface, speechSynthesisStream );
    free( speechSynthesisStream );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerGetStreamDataSize( IXAccessibilityImpl2 *iface, XSpeechSynthesizerStreamHandle speechSynthesisStream, SIZE_T *bufferSize )
{
    TRACE( "iface %p, speechSynthesisStream %p, bufferSize %p.\n", iface, speechSynthesisStream, bufferSize );
    if (!speechSynthesisStream || !bufferSize) return E_INVALIDARG;
    *bufferSize = sizeof(speechSynthesisStream->wav);
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerGetStreamData( IXAccessibilityImpl2 *iface, XSpeechSynthesizerStreamHandle speechSynthesisStream, SIZE_T bufferSize, void *buffer, SIZE_T *bufferUsed )
{
    SIZE_T copy_len;

    TRACE( "iface %p, speechSynthesisStream %p, bufferSize %Iu, buffer %p, bufferUsed %p.\n", iface, speechSynthesisStream, bufferSize, buffer, bufferUsed );
    if (!speechSynthesisStream || !buffer) return E_INVALIDARG;
    copy_len = sizeof(speechSynthesisStream->wav);
    if (bufferSize < copy_len) return HRESULT_FROM_WIN32( ERROR_INSUFFICIENT_BUFFER );
    memcpy( buffer, speechSynthesisStream->wav, copy_len );
    if (bufferUsed) *bufferUsed = copy_len;
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechToTextBeginHypothesisString( IXAccessibilityImpl2 *iface, const char *speakerName, const char *content, XSpeechToTextType type, UINT32 *hypothesisId )
{
    TRACE( "iface %p, speakerName %s, content %s, type %d, hypothesisId %p.\n", iface, debugstr_a( speakerName ), debugstr_a( content ), type, hypothesisId );
    if (!hypothesisId) return E_INVALIDARG;
    *hypothesisId = (UINT32)InterlockedIncrement( &next_hypothesis_id );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechToTextUpdateHypothesisString( IXAccessibilityImpl2 *iface, UINT32 hypothesisId, const char *content )
{
    TRACE( "iface %p, hypothesisId %u, content %s.\n", iface, hypothesisId, debugstr_a( content ) );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechToTextFinalizeHypothesisString( IXAccessibilityImpl2 *iface, UINT32 hypothesisId, const char *content )
{
    TRACE( "iface %p, hypothesisId %u, content %s.\n", iface, hypothesisId, debugstr_a( content ) );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechToTextCancelHypothesisString( IXAccessibilityImpl2 *iface, UINT32 hypothesisId )
{
    TRACE( "iface %p, hypothesisId %u.\n", iface, hypothesisId );
    return S_OK;
}

static HRESULT WINAPI x_accessibility_XSpeechSynthesizerCreateStreamFromSsml( IXAccessibilityImpl2 *iface, XSpeechSynthesizerHandle speechSynthesizer, const char *ssml, XSpeechSynthesizerStreamHandle *speechSynthesisStream )
{
    struct XSpeechSynthesizerStream *stream;

    TRACE( "iface %p, speechSynthesizer %p, ssml %s, speechSynthesisStream %p.\n", iface, speechSynthesizer, debugstr_a( ssml ), speechSynthesisStream );
    if (!speechSynthesizer || !ssml || !speechSynthesisStream) return E_INVALIDARG;
    if (!(stream = calloc( 1, sizeof(*stream) ))) return E_OUTOFMEMORY;
    memcpy( stream->wav, silent_wav_header, sizeof(stream->wav) );
    *speechSynthesisStream = stream;
    return S_OK;
}

static const struct IXAccessibilityImpl2Vtbl x_accessibility_vtbl =
{
    x_accessibility_QueryInterface,
    x_accessibility_AddRef,
    x_accessibility_Release,
    /* IXAccessibilityImpl/IXAccessibilityImpl2 methods */
    x_accessibility_XClosedCaptionGetProperties,
    x_accessibility_XClosedCaptionSetEnabled,
    x_accessibility_XHighContrastGetMode,
    x_accessibility_XSpeechToTextSetPositionHint,
    x_accessibility_XSpeechToTextSendString,
    x_accessibility_XSpeechSynthesizerEnumerateInstalledVoices,
    x_accessibility_XSpeechSynthesizerCreate,
    x_accessibility_XSpeechSynthesizerCloseHandle,
    x_accessibility_XSpeechSynthesizerSetDefaultVoice,
    x_accessibility_XSpeechSynthesizerSetCustomVoice,
    x_accessibility_XSpeechSynthesizerCreateStreamFromText,
    x_accessibility_XSpeechSynthesizerCloseStreamHandle,
    x_accessibility_XSpeechSynthesizerGetStreamDataSize,
    x_accessibility_XSpeechSynthesizerGetStreamData,
    x_accessibility_XSpeechToTextBeginHypothesisString,
    x_accessibility_XSpeechToTextUpdateHypothesisString,
    x_accessibility_XSpeechToTextFinalizeHypothesisString,
    x_accessibility_XSpeechToTextCancelHypothesisString,
    x_accessibility_XSpeechSynthesizerCreateStreamFromSsml,
};

static struct x_accessibility x_accessibility =
{
    {&x_accessibility_vtbl},
    0,
};

IXAccessibilityImpl *x_accessibility_impl = (IXAccessibilityImpl *)&x_accessibility.IXAccessibilityImpl2_iface;
