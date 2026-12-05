'use client';

import { codegenNativeComponent } from 'react-native';
import type { CodegenTypes as CT, HostComponent, ViewProps, ColorValue } from 'react-native';
type DirectionType = 'rtl' | 'ltr';

// eslint-disable-next-line @typescript-eslint/ban-types
type OnAttachedEvent = Readonly<{}>;
// eslint-disable-next-line @typescript-eslint/ban-types
type OnDetachedEvent = Readonly<{}>;
type OnPressHeaderBarButtonItemEvent = Readonly<{
  buttonId: string;
}>;
type OnPressHeaderBarButtonMenuItemEvent = Readonly<{
  menuId: string;
}>;
type BackButtonDisplayMode = 'minimal' | 'default' | 'generic';
type BlurEffect = 'none' | 'extraLight' | 'light' | 'dark' | 'regular' | 'prominent' | 'systemUltraThinMaterial' | 'systemThinMaterial' | 'systemMaterial' | 'systemThickMaterial' | 'systemChromeMaterial' | 'systemUltraThinMaterialLight' | 'systemThinMaterialLight' | 'systemMaterialLight' | 'systemThickMaterialLight' | 'systemChromeMaterialLight' | 'systemUltraThinMaterialDark' | 'systemThinMaterialDark' | 'systemMaterialDark' | 'systemThickMaterialDark' | 'systemChromeMaterialDark';
type UserInterfaceStyle = 'unspecified' | 'light' | 'dark';
export interface NativeProps extends ViewProps {
  onAttached?: CT.DirectEventHandler<OnAttachedEvent> | undefined;
  onDetached?: CT.DirectEventHandler<OnDetachedEvent> | undefined;
  backgroundColor?: ColorValue | undefined;
  backTitle?: string | undefined;
  backTitleFontFamily?: string | undefined;
  backTitleFontSize?: CT.Int32 | undefined;
  backTitleVisible?: CT.WithDefault<boolean, true>;
  color?: ColorValue | undefined;
  direction?: CT.WithDefault<DirectionType, 'ltr'>;
  hidden?: boolean | undefined;
  hideShadow?: boolean | undefined;
  largeTitle?: boolean | undefined;
  largeTitleFontFamily?: string | undefined;
  largeTitleFontSize?: CT.Int32 | undefined;
  largeTitleFontWeight?: string | undefined;
  largeTitleBackgroundColor?: ColorValue | undefined;
  largeTitleHideShadow?: boolean | undefined;
  largeTitleColor?: ColorValue | undefined;
  translucent?: boolean | undefined;
  title?: string | undefined;
  titleFontFamily?: string | undefined;
  titleFontSize?: CT.Int32 | undefined;
  titleFontWeight?: string | undefined;
  titleColor?: ColorValue | undefined;
  disableBackButtonMenu?: boolean | undefined;
  backButtonDisplayMode?: CT.WithDefault<BackButtonDisplayMode, 'default'>;
  hideBackButton?: boolean | undefined;
  backButtonInCustomView?: boolean | undefined;
  blurEffect?: CT.WithDefault<BlurEffect, 'none'>;
  // TODO: implement this props on iOS
  topInsetEnabled?: boolean | undefined;
  headerLeftBarButtonItems?: CT.UnsafeMixed[] | undefined;
  headerRightBarButtonItems?: CT.UnsafeMixed[] | undefined;
  onPressHeaderBarButtonItem?: CT.DirectEventHandler<OnPressHeaderBarButtonItemEvent> | undefined;
  onPressHeaderBarButtonMenuItem?: CT.DirectEventHandler<OnPressHeaderBarButtonMenuItemEvent> | undefined;
  synchronousShadowStateUpdatesEnabled?: CT.WithDefault<boolean, true>;

  // Experimental
  userInterfaceStyle?: CT.WithDefault<UserInterfaceStyle, 'unspecified'>;
  consumeTopInset?: CT.WithDefault<boolean, false>;
  consumeLeftInset?: CT.WithDefault<boolean, true>;
  consumeRightInset?: CT.WithDefault<boolean, true>;
  consumeBottomInset?: CT.WithDefault<boolean, true>;
  legacyTopInsetBehavior?: boolean | undefined;
}
const NativeComponentRegistry = require('react-native/Libraries/NativeComponent/NativeComponentRegistry');
const {
  ConditionallyIgnoredEventHandlers
} = require('react-native/Libraries/NativeComponent/ViewConfigIgnore');
let nativeComponentName = 'RNSScreenStackHeaderConfig';
export const __INTERNAL_VIEW_CONFIG = {
  uiViewClassName: "RNSScreenStackHeaderConfig",
  directEventTypes: {
    topAttached: {
      registrationName: "onAttached"
    },
    topDetached: {
      registrationName: "onDetached"
    },
    topPressHeaderBarButtonItem: {
      registrationName: "onPressHeaderBarButtonItem"
    },
    topPressHeaderBarButtonMenuItem: {
      registrationName: "onPressHeaderBarButtonMenuItem"
    }
  },
  validAttributes: {
    backgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    backTitle: true,
    backTitleFontFamily: true,
    backTitleFontSize: true,
    backTitleVisible: true,
    color: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    direction: true,
    hidden: true,
    hideShadow: true,
    largeTitle: true,
    largeTitleFontFamily: true,
    largeTitleFontSize: true,
    largeTitleFontWeight: true,
    largeTitleBackgroundColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    largeTitleHideShadow: true,
    largeTitleColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    translucent: true,
    title: true,
    titleFontFamily: true,
    titleFontSize: true,
    titleFontWeight: true,
    titleColor: require('react-native/Libraries/Components/View/ReactNativeStyleAttributes').colorAttribute,
    disableBackButtonMenu: true,
    backButtonDisplayMode: true,
    hideBackButton: true,
    backButtonInCustomView: true,
    blurEffect: true,
    topInsetEnabled: true,
    headerLeftBarButtonItems: true,
    headerRightBarButtonItems: true,
    synchronousShadowStateUpdatesEnabled: true,
    userInterfaceStyle: true,
    consumeTopInset: true,
    consumeLeftInset: true,
    consumeRightInset: true,
    consumeBottomInset: true,
    legacyTopInsetBehavior: true,
    ...ConditionallyIgnoredEventHandlers({
      onAttached: true,
      onDetached: true,
      onPressHeaderBarButtonItem: true,
      onPressHeaderBarButtonMenuItem: true
    })
  }
};
export default NativeComponentRegistry.get(nativeComponentName, () => __INTERNAL_VIEW_CONFIG);
