import codegenNativeCommands from 'react-native/Libraries/Utilities/codegenNativeCommands';
import codegenNativeComponent from 'react-native/Libraries/Utilities/codegenNativeComponent';
import type { HostComponent } from 'react-native';
import type { ViewProps } from 'react-native/Libraries/Components/View/ViewPropTypes';
import type { DirectEventHandler, Double, Int32 } from 'react-native/Libraries/Types/CodegenTypes';
type KeyboardMoveEvent = Readonly<{
  height: Double;
  progress: Double;
  duration: Int32;
  target: Int32;
}>;
type FocusedInputLayoutChangedEvent = Readonly<{
  target: Int32;
  parentScrollViewTarget: Int32;
  layout: {
    x: Double;
    y: Double;
    width: Double;
    height: Double;
    absoluteX: Double;
    absoluteY: Double;
    contentX: Double;
    contentY: Double;
  };
}>;
type FocusedInputTextChangedEvent = Readonly<{
  text: string;
}>;
type FocusedInputSelectionChangedEvent = Readonly<{
  target: Int32;
  selection: {
    start: {
      x: Double;
      y: Double;
      position: Int32;
    };
    end: {
      x: Double;
      y: Double;
      position: Int32;
    };
  };
}>;
export interface NativeProps extends ViewProps {
  // props
  enabled?: boolean;
  statusBarTranslucent?: boolean;
  navigationBarTranslucent?: boolean;
  preserveEdgeToEdge?: boolean;
  // callbacks
  /// keyboard
  onKeyboardMoveStart?: DirectEventHandler<KeyboardMoveEvent>;
  onKeyboardMove?: DirectEventHandler<KeyboardMoveEvent>;
  onKeyboardMoveEnd?: DirectEventHandler<KeyboardMoveEvent>;
  onKeyboardMoveInteractive?: DirectEventHandler<KeyboardMoveEvent>;
  /// focused input
  onFocusedInputLayoutChanged?: DirectEventHandler<FocusedInputLayoutChangedEvent>;
  onFocusedInputTextChanged?: DirectEventHandler<FocusedInputTextChangedEvent>;
  onFocusedInputSelectionChanged?: DirectEventHandler<FocusedInputSelectionChangedEvent>;
}
interface NativeCommands {
  synchronizeFocusedInputLayout: (viewRef: React.ElementRef<HostComponent<NativeProps>>) => void;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'OneKeyboardControllerView';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "OneKeyboardControllerView",
  directEventTypes: {
    topKeyboardMoveStart: {
      registrationName: "onKeyboardMoveStart"
    },
    topKeyboardMove: {
      registrationName: "onKeyboardMove"
    },
    topKeyboardMoveEnd: {
      registrationName: "onKeyboardMoveEnd"
    },
    topKeyboardMoveInteractive: {
      registrationName: "onKeyboardMoveInteractive"
    },
    topFocusedInputLayoutChanged: {
      registrationName: "onFocusedInputLayoutChanged"
    },
    topFocusedInputTextChanged: {
      registrationName: "onFocusedInputTextChanged"
    },
    topFocusedInputSelectionChanged: {
      registrationName: "onFocusedInputSelectionChanged"
    }
  },
  validAttributes: {
    enabled: true,
    statusBarTranslucent: true,
    navigationBarTranslucent: true,
    preserveEdgeToEdge: true,
    ...ConditionallyIgnoredEventHandlers({
      onKeyboardMoveStart: true,
      onKeyboardMove: true,
      onKeyboardMoveEnd: true,
      onKeyboardMoveInteractive: true,
      onFocusedInputLayoutChanged: true,
      onFocusedInputTextChanged: true,
      onFocusedInputSelectionChanged: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  synchronizeFocusedInputLayout(ref) {
    dispatchCommand(ref, "synchronizeFocusedInputLayout", []);
  }
};
