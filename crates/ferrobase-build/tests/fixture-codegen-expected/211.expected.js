'use client';

import { codegenNativeCommands, codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, ViewProps, ColorValue, HostComponent } from 'react-native';

// eslint-disable-next-line @typescript-eslint/ban-types
export type SearchBarEvent = Readonly<{}>;
export type SearchButtonPressedEvent = Readonly<{
  text?: string | undefined;
}>;
export type ChangeTextEvent = Readonly<{
  text?: string | undefined;
}>;
type SearchBarPlacement = 'automatic' | 'inline' // deprecated starting from iOS 26
| 'stacked' | 'integrated' | 'integratedButton' | 'integratedCentered';
type AutoCapitalizeType = 'systemDefault' | 'none' | 'words' | 'sentences' | 'characters';
type OptionalBoolean = 'undefined' | 'false' | 'true';
export interface NativeProps extends ViewProps {
  onSearchFocus?: CT.DirectEventHandler<SearchBarEvent> | null | undefined;
  onSearchBlur?: CT.DirectEventHandler<SearchBarEvent> | null | undefined;
  onSearchButtonPress?: CT.DirectEventHandler<SearchButtonPressedEvent> | null | undefined;
  onCancelButtonPress?: CT.DirectEventHandler<SearchBarEvent> | null | undefined;
  onChangeText?: CT.DirectEventHandler<ChangeTextEvent> | null | undefined;
  hideWhenScrolling?: CT.WithDefault<boolean, true>;
  autoCapitalize?: CT.WithDefault<AutoCapitalizeType, 'systemDefault'>;
  placeholder?: string | undefined;
  placement?: CT.WithDefault<SearchBarPlacement, 'automatic'>;
  allowToolbarIntegration?: CT.WithDefault<boolean, true>;
  obscureBackground?: CT.WithDefault<OptionalBoolean, 'undefined'>;
  hideNavigationBar?: CT.WithDefault<OptionalBoolean, 'undefined'>;
  cancelButtonText?: string | undefined;
  // TODO: implement these on iOS
  barTintColor?: ColorValue | undefined;
  tintColor?: ColorValue | undefined;
  textColor?: ColorValue | undefined;

  // Android only
  autoFocus?: CT.WithDefault<boolean, false>;
  disableBackButtonOverride?: boolean | undefined;
  // TODO: consider creating enum here
  inputType?: string | undefined;
  onClose?: CT.DirectEventHandler<SearchBarEvent> | null | undefined;
  onOpen?: CT.DirectEventHandler<SearchBarEvent> | null | undefined;
  hintTextColor?: ColorValue | undefined;
  headerIconColor?: ColorValue | undefined;
  shouldShowHintSearchIcon?: CT.WithDefault<boolean, true>;
}
type ComponentType = HostComponent<NativeProps>;
interface NativeCommands {
  blur: (instance: React.ComponentRef<ComponentType>) => void;
  focus: (instance: React.ComponentRef<ComponentType>) => void;
  clearText: (instance: React.ComponentRef<ComponentType>) => void;
  toggleCancelButton: (instance: React.ComponentRef<ComponentType>, flag: boolean) => void;
  setText: (instance: React.ComponentRef<ComponentType>, text: string) => void;
  cancelSearch: (instance: React.ComponentRef<ComponentType>) => void;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
const {
  dispatchCommand
} = require("react-native/Libraries/ReactNative/RendererProxy");
let nativeComponentName = 'RNSSearchBar';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSSearchBar",
  directEventTypes: {
    topSearchFocus: {
      registrationName: "onSearchFocus"
    },
    topSearchBlur: {
      registrationName: "onSearchBlur"
    },
    topSearchButtonPress: {
      registrationName: "onSearchButtonPress"
    },
    topCancelButtonPress: {
      registrationName: "onCancelButtonPress"
    },
    topChangeText: {
      registrationName: "onChangeText"
    },
    topClose: {
      registrationName: "onClose"
    },
    topOpen: {
      registrationName: "onOpen"
    }
  },
  validAttributes: {
    hideWhenScrolling: true,
    autoCapitalize: true,
    placeholder: true,
    placement: true,
    allowToolbarIntegration: true,
    obscureBackground: true,
    hideNavigationBar: true,
    cancelButtonText: true,
    barTintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    tintColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    textColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    autoFocus: true,
    disableBackButtonOverride: true,
    inputType: true,
    hintTextColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    headerIconColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    shouldShowHintSearchIcon: true,
    ...ConditionallyIgnoredEventHandlers({
      onSearchFocus: true,
      onSearchBlur: true,
      onSearchButtonPress: true,
      onCancelButtonPress: true,
      onChangeText: true,
      onClose: true,
      onOpen: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
export const Commands = {
  blur(ref) {
    dispatchCommand(ref, "blur", []);
  },
  focus(ref) {
    dispatchCommand(ref, "focus", []);
  },
  clearText(ref) {
    dispatchCommand(ref, "clearText", []);
  },
  toggleCancelButton(ref, flag) {
    dispatchCommand(ref, "toggleCancelButton", [flag]);
  },
  setText(ref, text) {
    dispatchCommand(ref, "setText", [text]);
  },
  cancelSearch(ref) {
    dispatchCommand(ref, "cancelSearch", []);
  }
};
